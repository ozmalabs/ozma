// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 6 (contract ABI 1.3) vectors, the `revision_6`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a47 at 2586ada), through the crate.

mod common;

use common::r5::*;

#[test]
fn manifest_cases_r6() {
    let Some(m) = manifests_file() else { return };
    assert!(manifest_cases(&m, &m["revision_6"], 6) >= 30);
}

#[test]
fn set_cases_r6() {
    let Some(m) = manifests_file() else { return };
    assert!(set_cases(&m, &m["revision_6"], &m["revision_5"]["route_policy"], 6) >= 2);
}
