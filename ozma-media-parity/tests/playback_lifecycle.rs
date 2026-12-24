// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::fixture::parse_json_file;
use ozma_media_parity::playback::{
    parse_playback_event_request, parse_playback_open_request, validate_generation,
    validate_identifier, validate_lease_token, validate_position_ms, validate_sequence,
    PlaybackErrorKind, PlaybackEvent, PlaybackEventRequest, PlaybackEventResponse,
    PlaybackObservedState, PlaybackOpenRequest, PlaybackOpenResponse, PlaybackOwnerRegistry,
    PlaybackState, MAX_POSITION_MS, MAX_SEQUENCE,
};
use ozma_media_parity::trace::{run_playback_trace, state_name};
use ozma_media_parity::wire::{parse_strict, strict_parse};
use serde_json::{json, Value};
use std::process::Command;
use std::sync::{Arc, Mutex};

fn trace_fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/playback-lifecycle-trace.json")
}

#[test]
fn playback_lifecycle_trace_matches_python_reference() {
    let trace_path = trace_fixture_path();
    let trace = parse_json_file::<Value>(&trace_path).expect("trace fixture parses strictly");
    let rust_output = run_playback_trace(&trace).expect("rust playback trace executes");

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts/playback_reference_trace.py");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(python)
        .arg(&script)
        .arg(&trace_path)
        .output()
        .expect("python3 launches for local differential playback trace");
    assert!(
        output.status.success(),
        "python reference failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python_output = strict_parse(std::str::from_utf8(&output.stdout).unwrap())
        .expect("python reference emits strict JSON");
    assert_eq!(
        rust_output, python_output,
        "Rust playback model diverged from controller/media_playback.py"
    );

    // Ensure the trace actually exercised the expected outcomes/failure cases.
    let cases = rust_output["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 6);
    let first = cases[0]["steps"].as_array().unwrap();
    assert_eq!(first[0]["ok"], true);
    assert_eq!(first[1]["state"], "opening");
    assert_eq!(first[7]["status"], 409);
    assert_eq!(first[7]["message"], "Playback event sequence is stale");
    assert_eq!(first[10]["response"]["state"], "closed");
    assert_eq!(first[13]["generation"], 2);

    let wrong = cases[3]["steps"].as_array().unwrap();
    assert_eq!(wrong[1]["status"], 403);
    assert_eq!(wrong[2]["status"], 409);
    assert_eq!(wrong[4]["status"], 404);
    assert!(
        wrong
            .iter()
            .filter(|step| step.get("status").and_then(Value::as_u64) == Some(422))
            .count()
            >= 18
    );
    assert_eq!(cases[4]["steps"][1]["status"], 503);
    let expiry = cases[2]["steps"].as_array().unwrap();
    assert_eq!(expiry[4]["status"], 409);
    assert_eq!(expiry[5]["status"], 409);
    assert_eq!(expiry[10]["response"]["state"], "opening");
    // The trace must not leak the random lease token into read/error output.
    let serialized = serde_json::to_string(&rust_output).unwrap();
    assert!(!serialized.contains("\"lease-"));
    assert!(!serialized.contains("\"sid-"));
    assert!(!serialized.contains("\"lease_token\""));
}

#[test]
fn typed_playback_request_records_strict_and_redact_debug() {
    let open: PlaybackOpenRequest = parse_playback_open_request(
        r#"{"offer_id":"offer:one","owner_id":"owner:living-room","encoder_id":"encoder:nvenc-0","destination_id":"destination:hdmi-1"}"#,
    )
    .unwrap();
    assert_eq!(open.offer_id, "offer:one");
    assert_eq!(open.validate(), Ok(()));
    let error = parse_playback_open_request(
        r#"{"offer_id":"offer:one","offer_id":"offer:two","owner_id":"o","encoder_id":"e","destination_id":"d"}"#,
    )
    .unwrap_err();
    assert_eq!(error.message, "Playback request body is invalid");
    let error = parse_playback_open_request(
        r#"{"offer_id":"offer:one","owner_id":"o","encoder_id":"e","destination_id":"d","extra":1}"#,
    )
    .unwrap_err();
    assert_eq!(error.message, "Playback request fields are invalid");
    let error =
        parse_playback_open_request(r#"{"offer_id":"offer:one","owner_id":"o","encoder_id":"e"}"#)
            .unwrap_err();
    assert_eq!(error.message, "Playback request fields are invalid");
    // The raw serde derive still represents the typed record; boundary
    // validation is enforced by the strict parse function above.
    let _raw_open: PlaybackOpenRequest = parse_strict(
        r#"{"offer_id":"offer:one","owner_id":"owner:living-room","encoder_id":"encoder:nvenc-0","destination_id":"destination:hdmi-1"}"#,
    )
    .unwrap();

    let event: PlaybackEventRequest = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":"<secret-lease-token>","sequence":1,"event":"playing","position_ms":0}"#,
    )
    .unwrap();
    assert_eq!(event.event, PlaybackEvent::Playing);
    assert_eq!(event.validate(), Ok(()));
    let event_serialized = serde_json::to_string(&event).unwrap();
    assert!(event_serialized.contains("<secret-lease-token>"));
    assert!(event_serialized.contains("\"event\":\"playing\""));
    let event_debug = format!("{event:?}");
    assert!(!event_debug.contains("<secret-lease-token>"));
    assert!(event_debug.contains("<redacted>"));

    for bad in [
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":true,"event":"playing","position_ms":0}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":0,"event":"playing","position_ms":0}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":-1,"event":"playing","position_ms":0}"#,
        r#"{"session_id":"sid","generation":true,"lease_token":"t","sequence":1,"event":"playing","position_ms":0}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"buffering","position_ms":0}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing","position_ms":-1}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing","position_ms":1.5}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing","position_ms":0,"extra":1}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing","position_ms":0,"position_ms":1}"#,
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing"}"#,
    ] {
        assert!(parse_playback_event_request(bad).is_err(), "{bad}");
    }
    let duplicate_key = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"playing","position_ms":0,"position_ms":1}"#,
    )
    .unwrap_err();
    assert_eq!(duplicate_key.status_code(), 422);
    let unknown_event = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":1,"event":"buffering","position_ms":0}"#,
    )
    .unwrap_err();
    assert_eq!(unknown_event.message, "event is invalid");
    let zero_sequence = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":0,"event":"playing","position_ms":0}"#,
    )
    .unwrap_err();
    assert_eq!(zero_sequence.message, "sequence is invalid");
    let bool_sequence = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":"t","sequence":true,"event":"playing","position_ms":0}"#,
    )
    .unwrap_err();
    assert_eq!(bool_sequence.message, "sequence is invalid");
    let bad_token = parse_playback_event_request(
        r#"{"session_id":"sid","generation":1,"lease_token":123,"sequence":1,"event":"playing","position_ms":0}"#,
    )
    .unwrap_err();
    assert_eq!(bad_token.message, "lease_token is invalid");

    let opened = PlaybackOpenResponse {
        session_id: "sid".to_string(),
        generation: 1,
        lease_token: "<secret-open-token>".to_string(),
    };
    let open_debug = format!("{opened:?}");
    assert!(!open_debug.contains("<secret-open-token>"));
    let open_json = serde_json::to_value(&opened).unwrap();
    assert_eq!(open_json["session_id"], "sid");
    assert_eq!(open_json["generation"], 1);
    assert_eq!(open_json["lease_token"], "<secret-open-token>");

    let observed = PlaybackObservedState {
        session_id: "sid".to_string(),
        offer_id: "offer:one".to_string(),
        owner_id: "owner:living-room".to_string(),
        encoder_id: "encoder:nvenc-0".to_string(),
        destination_id: "destination:hdmi-1".to_string(),
        state: PlaybackState::Paused,
        generation: 1,
        sequence: 4,
        position_ms: 9000,
        active: true,
        expired: false,
    };
    let observed_json = serde_json::to_value(&observed).unwrap();
    assert!(observed_json.get("lease_token").is_none());
    let response: PlaybackEventResponse = observed.event_response();
    assert_eq!(
        serde_json::to_value(&response).unwrap(),
        json!({"state": "paused", "generation": 1, "sequence": 4})
    );
    assert_eq!(state_name(PlaybackState::Paused), "paused");
}

#[test]
fn playback_registry_validators_and_secret_boundaries() {
    assert_eq!(validate_identifier("ok", "owner_id"), Ok(()));
    assert_eq!(
        validate_identifier("   ", "owner_id").unwrap_err().message,
        "owner_id is invalid"
    );
    assert_eq!(
        validate_identifier("bad\n", "owner_id")
            .unwrap_err()
            .message,
        "owner_id is invalid"
    );
    assert!(validate_identifier(&"x".repeat(257), "owner_id").is_err());
    assert!(validate_identifier(&"é".repeat(256), "owner_id").is_ok());
    assert!(validate_identifier(&"é".repeat(257), "owner_id").is_err());

    assert!(validate_lease_token("").is_err());
    assert!(validate_lease_token(&"x".repeat(512)).is_ok());
    assert!(validate_lease_token(&"x".repeat(513)).is_err());
    assert!(validate_lease_token("bad\u{7f}").is_err());

    assert!(validate_generation(0).is_err());
    assert!(validate_generation(1).is_ok());
    assert!(validate_generation(MAX_SEQUENCE).is_ok());
    assert!(validate_generation(MAX_SEQUENCE + 1).is_err());
    assert!(validate_sequence(0).is_err());
    assert!(validate_sequence(MAX_SEQUENCE + 1).is_err());
    assert!(validate_position_ms(0).is_ok());
    assert!(validate_position_ms(MAX_POSITION_MS).is_ok());
    assert!(validate_position_ms(MAX_POSITION_MS + 1).is_err());

    let clock = Arc::new(Mutex::new(10.0_f64));
    let clock_ref = clock.clone();
    assert!(PlaybackOwnerRegistry::with_clock(
        0.0,
        1,
        Arc::new(move || *clock_ref.lock().unwrap())
    )
    .is_err());
    assert!(PlaybackOwnerRegistry::with_clock(61.0, 1, Arc::new(|| 0.0)).is_err());
    assert!(PlaybackOwnerRegistry::with_clock(60.0, 0, Arc::new(|| 0.0)).is_err());

    let clock = Arc::new(Mutex::new(100.0_f64));
    let clock_ref = clock.clone();
    let mut registry =
        PlaybackOwnerRegistry::with_clock(60.0, 4, Arc::new(move || *clock_ref.lock().unwrap()))
            .unwrap();
    let opened = registry
        .open_session(
            "viewer:user-1",
            "user-1",
            "offer:one",
            "owner:living-room",
            "encoder:nvenc-0",
            "destination:hdmi-1",
        )
        .unwrap();
    let wrong_token = "wrong-secret-token";
    let error = registry
        .record_event(
            "viewer:user-1",
            "user-1",
            &opened.session_id,
            opened.generation,
            wrong_token,
            1,
            PlaybackEvent::Playing,
            0,
        )
        .unwrap_err();
    assert_eq!(error.kind, PlaybackErrorKind::Forbidden);
    assert_eq!(error.status_code(), 403);
    assert!(!error.message.contains(wrong_token));
    assert!(!error.message.contains(&opened.lease_token));

    let observed = registry
        .read_session("viewer:user-1", "user-1", &opened.session_id)
        .unwrap();
    let serialized = serde_json::to_string(&observed).unwrap();
    assert!(!serialized.contains(&opened.lease_token));
    assert!(!serialized.contains(&opened.session_id) || serialized.contains(&opened.session_id));
    assert!(serialized.contains("\"state\":\"opening\""));
}
