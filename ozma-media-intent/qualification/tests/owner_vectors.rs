// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native execution of the pinned I5 readiness corpus against the Rust port.

use ozma_media_qualification::owner::{parse_media_binding, MediaBinding, MediaOwnerTrace};
use ozma_media_qualification::{
    run_authoritative_owner_trace, run_owner_trace, RunOutcome, AUTHORITATIVE_I5_VECTORS_JSON,
};
use serde_json::{json, Value};

const VECTORS: &str = AUTHORITATIVE_I5_VECTORS_JSON;

#[test]
fn i5_readiness_vectors_execute_natively() {
    let outcome: RunOutcome = run_owner_trace(VECTORS);
    assert!(outcome.ok, "owner vector errors: {:#?}", outcome.errors);
    assert_eq!(outcome.cases, 13);
    let embedded = run_authoritative_owner_trace();
    assert_eq!(embedded, outcome);
}

#[test]
fn run_owner_trace_reports_invalid_json() {
    let outcome = run_owner_trace("{not-json");
    assert!(!outcome.ok);
    assert_eq!(outcome.cases, 0);
    assert!(outcome.errors[0].contains("invalid JSON input"));
}

#[test]
fn parse_media_binding_rejects_booleans_zero_and_empty_identities() {
    assert!(parse_media_binding(&json!(["owner-A", true])).is_none());
    assert!(parse_media_binding(&json!(["owner-A", false])).is_none());
    assert!(parse_media_binding(&json!(["owner-A", 0])).is_none());
    assert!(parse_media_binding(&json!(["owner-A", -1])).is_none());
    assert!(parse_media_binding(&json!(["owner-A", 1.5])).is_none());
    assert!(parse_media_binding(&json!(["", 1])).is_none());
    assert!(parse_media_binding(&json!([1, 1])).is_none());
    assert!(parse_media_binding(&json!(["owner-A"])).is_none());
    assert_eq!(
        parse_media_binding(&json!(["owner-A", 1])),
        Some(MediaBinding::new("owner-A", 1))
    );
}

fn source_delta(trace: &mut MediaOwnerTrace) -> ozma_media_qualification::owner::Delta {
    let (delta, transition) = trace.enqueue("pause", json!(true));
    assert!(transition.accepted == vec![1]);
    delta.expect("delta")
}

#[test]
fn encoder_destination_and_feedback_transitions_keep_owner_distinct() {
    let mut trace = MediaOwnerTrace::new("playback-owner", "nvenc-0", "sink-a").unwrap();
    let delta = source_delta(&mut trace);
    let removed = trace.remove_encoder(Some("software-encoder"));
    assert_eq!(removed.cancelled, vec![1]);
    assert!(removed.refused.is_none());
    assert_eq!(trace.state.owner, MediaBinding::new("playback-owner", 1));
    assert_eq!(
        trace.state.encoder,
        Some(MediaBinding::new("software-encoder", 2))
    );
    assert_eq!(trace.state.confirmed_state, "unknown");
    assert_eq!(trace.state.playing, None);
    assert!(!trace.state.feedback_available);
    assert_eq!(trace.state.effect_count, 0);

    // Old encoder receipt is refused with zero effect and unchanged state.
    let before = trace.state.clone();
    let refused = trace.owner_receipt_typed(
        &delta,
        &MediaBinding::new("playback-owner", 1),
        &MediaBinding::new("nvenc-0", 1),
        &MediaBinding::new("sink-a", 1),
        "paused",
    );
    assert_eq!(
        refused.refused.as_deref(),
        Some("stale_or_unbound_owner_receipt")
    );
    assert_eq!(trace.state, before);

    // The fallback encoder never establishes confirmed state by itself.
    let rebound = trace.bind_feedback_raw(
        Some(MediaBinding::new("playback-owner", 1)),
        Some(MediaBinding::new("software-encoder", 2)),
        Some(MediaBinding::new("sink-a", 1)),
    );
    assert!(rebound.feedback_bound);
    assert_eq!(trace.state.confirmed_state, "unknown");
    assert_eq!(
        trace.state.confirmed_encoder,
        MediaBinding::new("nvenc-0", 1)
    );

    let (fresh_delta, accepted) = trace.enqueue("pause", json!(true));
    assert_eq!(accepted.accepted, vec![2]);
    let fresh = fresh_delta.expect("fresh delta");
    let confirmed = trace.owner_receipt_typed(
        &fresh,
        &MediaBinding::new("playback-owner", 1),
        &MediaBinding::new("software-encoder", 2),
        &MediaBinding::new("sink-a", 1),
        "paused",
    );
    assert!(confirmed.confirmed);
    assert_eq!(trace.state.confirmed_state, "paused");
    assert_eq!(trace.state.effect_count, 1);
    assert_eq!(
        trace.state.confirmed_encoder,
        MediaBinding::new("software-encoder", 2)
    );
}

#[test]
fn rerunning_embedded_vectors_after_external_diagnostic_json_remains_stable() {
    // Ensure the fixture is pure JSON and the runner is deterministic.
    let first = run_owner_trace(VECTORS);
    let second = run_owner_trace(VECTORS);
    assert_eq!(first, second);
    let parsed: Value = serde_json::from_str(VECTORS).unwrap();
    assert_eq!(parsed["cases"].as_array().unwrap().len(), 13);
}
