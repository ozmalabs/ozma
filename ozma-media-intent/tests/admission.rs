// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native live-input mutation tests for the runtime playback admission gate.

use ozma_media_intent::{admit_playback, ADMISSION_BUFFER_LEN};
use serde_json::{json, Value};

fn valid_input() -> Value {
    json!({
        "owner_id": "viewer-player-7",
        "encoder_id": "encoder-transcode-2",
        "destination_id": "living-room-output",
        "session_id": "playback-session-9f2c",
        "generation": 3,
        "sequence": 4,
        "feedback": true,
        "writer_count": 1,
        "stop_reachable": true,
        "status_available": true,
        "operation": "play",
        "state": "playing"
    })
}

fn admit(value: &Value) -> bool {
    admit_playback(value.to_string().as_bytes())
}

#[test]
fn live_ready_play_is_admitted_before_observations() {
    let mut input = valid_input();
    input["state"] = json!("ready");
    input["operation"] = json!("play");
    input["sequence"] = json!(0);
    assert_eq!(admit(&input), true);

    // Later ready with a positive sequence remains admissible.
    input["sequence"] = json!(1);
    assert_eq!(admit(&input), true);
}

#[test]
fn live_playing_and_paused_require_positive_sequence() {
    for state in ["playing", "paused"] {
        for operation in ["play", "pause", "seek", "resume", "stop"] {
            let mut input = valid_input();
            input["state"] = json!(state);
            input["operation"] = json!(operation);
            input["sequence"] = json!(0);
            assert_eq!(
                admit(&input),
                false,
                "{state}/{operation} with sequence 0 must be refused"
            );
            input["sequence"] = json!(1);
            assert_eq!(
                admit(&input),
                true,
                "{state}/{operation} with sequence 1 must be admitted"
            );
        }
    }
}

#[test]
fn live_terminal_and_unknown_states_are_refused() {
    for state in ["ended", "failed", "unknown"] {
        for operation in ["play", "pause", "seek", "resume", "stop"] {
            let mut input = valid_input();
            input["state"] = json!(state);
            input["operation"] = json!(operation);
            input["sequence"] = json!(2);
            assert_eq!(admit(&input), false, "{state}/{operation}");
        }
    }
}

#[test]
fn live_identity_mutations_are_refused_without_fixture_values() {
    let baseline = valid_input();
    assert_eq!(admit(&baseline), true);

    for field in ["owner_id", "encoder_id", "destination_id", "session_id"] {
        for bad in [
            "",
            "   ",
            " leading",
            "trailing ",
            "line\nbreak",
            "nul\0byte",
        ] {
            let mut input = baseline.clone();
            input[field] = json!(bad);
            assert_eq!(admit(&input), false, "{field}={bad:?}");
        }
        let mut long = baseline.clone();
        long[field] = json!("x".repeat(513));
        assert_eq!(admit(&long), false, "{field} too long");
        let mut wrong_type = baseline.clone();
        wrong_type[field] = json!(17);
        assert_eq!(admit(&wrong_type), false, "{field} wrong type");
    }

    // Arbitrary valid live identities are not pinned to fixture names.
    let mut fresh = baseline;
    fresh["owner_id"] = json!("owner-new-york-42");
    fresh["encoder_id"] = json!("gpu-nvenc-av1-0");
    fresh["destination_id"] = json!("hdmi-tv-kitchen");
    fresh["session_id"] = json!("sess-2026-12-24-01");
    assert_eq!(admit(&fresh), true);
}

#[test]
fn live_feedback_writer_and_stop_mutations_flip_admission() {
    let baseline = valid_input();
    assert_eq!(admit(&baseline), true);

    let mut input = baseline.clone();
    input["feedback"] = json!(false);
    assert_eq!(admit(&input), false);

    for count in [-1, 0, 2, 7] {
        let mut input = baseline.clone();
        input["writer_count"] = json!(count);
        assert_eq!(admit(&input), false, "writer_count={count}");
    }

    let mut input = baseline.clone();
    input["stop_reachable"] = json!(false);
    assert_eq!(admit(&input), false);

    let mut input = baseline.clone();
    input["status_available"] = json!(false);
    assert_eq!(admit(&input), false);

    // Stop reachability and status availability are independent requirements.
    let mut input = baseline.clone();
    input["stop_reachable"] = json!(true);
    input["status_available"] = json!(false);
    assert_eq!(admit(&input), false);
    input["stop_reachable"] = json!(false);
    input["status_available"] = json!(true);
    assert_eq!(admit(&input), false);

    // Stop reachability and status presentation are required even before
    // observations.
    let mut ready = baseline;
    ready["state"] = json!("ready");
    ready["operation"] = json!("play");
    ready["sequence"] = json!(0);
    ready["stop_reachable"] = json!(false);
    assert_eq!(admit(&ready), false);
    ready["stop_reachable"] = json!(true);
    ready["status_available"] = json!(false);
    assert_eq!(admit(&ready), false);
}

#[test]
fn live_schema_is_exact_and_rejects_malformed_json() {
    let baseline = valid_input();
    assert_eq!(admit(&baseline), true);

    let mut zero_generation = baseline.clone();
    zero_generation["generation"] = json!(0);
    assert_eq!(admit(&zero_generation), false);

    for field in ["generation", "sequence", "writer_count"] {
        for bad in [json!(-1), json!(true), json!("1"), json!(1.5), json!(null)] {
            let mut input = baseline.clone();
            input[field] = bad;
            assert_eq!(admit(&input), false, "{field} wrong type");
        }
    }
    for field in ["feedback", "stop_reachable", "status_available"] {
        for bad in [json!(1), json!("true"), json!(null)] {
            let mut input = baseline.clone();
            input[field] = bad;
            assert_eq!(admit(&input), false, "{field} wrong type");
        }
    }
    for (field, bad) in [
        ("operation", "start"),
        ("operation", "Play"),
        ("state", "buffering"),
        ("state", "Playing"),
    ] {
        let mut input = baseline.clone();
        input[field] = json!(bad);
        assert_eq!(admit(&input), false, "{field}={bad}");
    }

    let mut missing = baseline.clone();
    missing.as_object_mut().unwrap().remove("session_id");
    assert_eq!(admit(&missing), false);

    // status_available is mandatory and absent input must be refused.
    let mut missing_status = baseline.clone();
    missing_status
        .as_object_mut()
        .unwrap()
        .remove("status_available");
    assert_eq!(admit(&missing_status), false);

    let mut extra = baseline.clone();
    extra["extra_field"] = json!(true);
    assert_eq!(admit(&extra), false);

    let mut object = baseline.to_string();
    object.insert_str(1, "\"owner_id\":\"duplicate\",");
    assert!(!admit_playback(object.as_bytes()));

    for raw in [
        b"".as_slice(),
        b"null",
        b"[]",
        b"{}",
        b"{broken",
        b"{\"owner_id\":\"x\"} trailing",
        b"{\"owner_id\":\"\xff\"}",
    ] {
        assert!(!admit_playback(raw), "malformed input accepted: {raw:?}");
    }
}

#[test]
fn native_slices_accept_live_mutations_without_raw_pointer_abi() {
    let input = valid_input();
    let encoded = input.to_string().into_bytes();
    assert_eq!(admit_playback(&encoded), true);

    let mut refused = input;
    refused["status_available"] = json!(false);
    let refused = refused.to_string().into_bytes();
    assert_eq!(admit_playback(&refused), false);

    // Native admission takes ordinary slices; only the WASM ABI exposes the
    // fixed-size linear-memory buffer, exercised by tests/wasm_runner.mjs.
    let padded = format!("{}\n", String::from_utf8(encoded).unwrap()).into_bytes();
    assert_eq!(admit_playback(&padded), true);
    assert_eq!(admit_playback(&[]), false);
    assert_eq!(admit_playback(&vec![b'a'; ADMISSION_BUFFER_LEN + 1]), false);
}
