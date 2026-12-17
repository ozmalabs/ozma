// SPDX-License-Identifier: AGPL-3.0-only

use ozma_controller::legacy;
use ozma_controller_auth::api::{TOPIC_USER_CREATED, TOPIC_USER_DELETED};

#[test]
fn legacy_manifest_subscribes_to_user_created_and_deleted() {
    let document = legacy::document(&legacy::launcher_digest()).unwrap();
    let subscriptions: Vec<&str> = document
        .manifest
        .events
        .subscribe
        .iter()
        .map(|topic| topic.topic.as_str())
        .collect();

    assert!(subscriptions.contains(&TOPIC_USER_CREATED));
    assert!(subscriptions.contains(&TOPIC_USER_DELETED));
}
