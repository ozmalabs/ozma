// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Optional full external SDK parity check. This is the only test that reads
//! outside the Ozma checkout, and only when `OZMA_SDK_COHERENCE` is set.
//! Required default tests never depend on that sibling checkout.

use ozma_media_parity::fixture::external_sdk_root;
use ozma_media_parity::sdk::{load_excerpts, load_external_sdk_snapshot, Revision9Fixture};

#[test]
fn optional_external_sdk_parity_when_env_set() {
    let Some(root) = external_sdk_root() else {
        eprintln!(
            "OZMA_SDK_COHERENCE is not set; optional external SDK parity check was not selected"
        );
        return;
    };
    let external = load_external_sdk_snapshot(&root).unwrap_or_else(|error| {
        panic!(
            "OZMA_SDK_COHERENCE={} is set but external SDK parity cannot run: {error}",
            root.display()
        )
    });
    let vendored = Revision9Fixture::load().expect("vendored revision 9 fixture loads");
    let excerpts = load_excerpts().expect("local SDK excerpts load");

    assert_eq!(
        external.credential_context, vendored.credential_context,
        "external SDK revision_9.credential_context differs from ozma-capability vendored fixture"
    );
    assert_eq!(
        external.wire_schema, excerpts.wire_schema,
        "external SDK wire schema excerpts differ from local verbatim excerpts"
    );
    assert_eq!(
        external.capability_credential_declaration, excerpts.capability_credential_declaration,
        "external SDK capability credential declaration differs from local verbatim excerpt"
    );
    assert_eq!(
        external.prose_revision9, excerpts.prose_revision9,
        "external SDK Revision 9 prose differs from local verbatim excerpt"
    );
}
