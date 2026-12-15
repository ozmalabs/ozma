// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 7 (contract ABI 1.4) vectors, the `revision_7`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a47 at 2586ada), through the crate.

mod common;

use common::r5::*;

#[test]
fn manifest_cases_r7() {
    let Some(m) = manifests_file() else { return };
    assert!(manifest_cases(&m, &m["revision_7"], 7) >= 11);
}

#[test]
fn set_cases_r7() {
    let Some(m) = manifests_file() else { return };
    assert!(set_cases(&m, &m["revision_7"], &m["revision_7"]["route_policy"], 7) >= 8);
}
