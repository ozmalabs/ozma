// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_media_parity::fixture::parse_json_file;
use ozma_media_parity::owner_trace::{Delta, MediaOwnerTrace};
use ozma_media_parity::trace::run_owner_trace;
use ozma_media_parity::wire::strict_parse;
use serde_json::{json, Value};
use std::process::Command;

fn fixture_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../docs/media-migration/i5-readiness-vectors.json")
}

#[test]
fn owner_trace_reads_authoritative_source_and_matches_python_reference() {
    let source_path = fixture_path();
    let source = parse_json_file::<Value>(&source_path).unwrap();

    let rust_output = run_owner_trace(&source).expect("rust owner trace executes");
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/owner_reference_trace.py");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(python)
        .arg(&script)
        .arg(&source_path)
        .output()
        .expect("python3 launches for local differential owner trace");
    assert!(
        output.status.success(),
        "python owner reference failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let python_output =
        strict_parse(std::str::from_utf8(&output.stdout).unwrap()).expect("strict JSON");
    assert_eq!(
        rust_output, python_output,
        "Rust owner trace diverged from controller/media_owner_trace.py"
    );
    assert_eq!(rust_output["cases"].as_array().unwrap().len(), 13);
}

#[test]
fn owner_trace_expected_outcomes_including_refusals_and_single_use_receipts() {
    let fixture = parse_json_file::<Value>(&fixture_path()).unwrap();
    let output = run_owner_trace(&fixture).unwrap();
    assert_eq!(
        output["cases"].as_array().unwrap().len(),
        fixture["cases"].as_array().unwrap().len()
    );
    let mut refused_steps = 0;
    let mut confirmed_steps = 0;
    for (case, observed_case) in fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .zip(output["cases"].as_array().unwrap().iter())
    {
        assert_eq!(case["id"], observed_case["id"]);
        let steps = case["steps"].as_array().unwrap();
        let observed_steps = observed_case["steps"].as_array().unwrap();
        assert_eq!(steps.len(), observed_steps.len());
        for (index, (step, observed)) in steps.iter().zip(observed_steps.iter()).enumerate() {
            let op = step["op"].as_str().unwrap();
            let expected = &step["expected"];
            let result = &observed["result"];
            let state = &observed["state"];
            let previous = if index > 0 {
                Some(&observed_steps[index - 1]["state"])
            } else {
                None
            };
            let empty = Vec::<Value>::new();
            assert_eq!(
                result["accepted"].as_array().unwrap(),
                expected
                    .get("accepted")
                    .and_then(Value::as_array)
                    .unwrap_or(&empty),
                "{} step {index} accepted",
                case["id"]
            );
            assert_eq!(
                result["cancelled"].as_array().unwrap(),
                expected
                    .get("cancelled")
                    .and_then(Value::as_array)
                    .unwrap_or(&empty),
                "{} step {index} cancelled",
                case["id"]
            );
            assert_eq!(
                result["refused"],
                expected.get("refused").cloned().unwrap_or(Value::Null),
                "{} step {index} refused",
                case["id"]
            );
            if result["refused"].is_string() {
                refused_steps += 1;
                if let Some(previous) = previous {
                    assert_eq!(
                        state, previous,
                        "{} step {index}: refused step mutated state",
                        case["id"]
                    );
                }
            }
            if op == "receipt" {
                let should_confirm = !expected.as_object().unwrap().contains_key("refused");
                assert_eq!(
                    result["confirmed"], should_confirm,
                    "{} step {index}",
                    case["id"]
                );
                if should_confirm {
                    confirmed_steps += 1;
                    assert!(result["owner_receipt"].is_string());
                    assert!(state["pending"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|id| id != &step["delta"]));
                    if let Some(previous) = previous {
                        assert_eq!(
                            state["effect_count"].as_u64().unwrap(),
                            previous["effect_count"].as_u64().unwrap() + 1
                        );
                    }
                    assert_eq!(state["confirmed_encoder"], state["encoder"]);
                    assert_eq!(state["confirmed_destination"], state["destination"]);
                } else if let Some(previous) = previous {
                    assert_eq!(state["effect_count"], previous["effect_count"]);
                }
            }
            if op == "bind_feedback" {
                assert_eq!(
                    result["feedback_bound"],
                    !expected.as_object().unwrap().contains_key("refused"),
                    "{} step {index}",
                    case["id"]
                );
            }
            for (expected_key, state_key) in [
                ("confirmed", "confirmed_state"),
                ("owner", "owner"),
                ("playing", "playing"),
                ("feedback_available", "feedback_available"),
                ("feedback_bound", "feedback_binding"),
                ("encoder", "encoder"),
                ("destination", "destination"),
                ("pending", "pending"),
                ("effects", "effect_count"),
            ] {
                if let Some(expected_value) = expected.get(expected_key) {
                    assert_eq!(
                        &state[state_key], expected_value,
                        "{} step {index} state.{state_key}",
                        case["id"]
                    );
                }
            }
            let cancelled = result["cancelled"].as_array().unwrap();
            if !cancelled.is_empty() {
                let state_cancelled = state["cancelled"].as_array().unwrap();
                assert_eq!(
                    &state_cancelled[state_cancelled.len() - cancelled.len()..],
                    cancelled.as_slice()
                );
            }
            if let Some(previous) = previous {
                let accepted = result["accepted"].as_array().unwrap();
                if !accepted.is_empty() {
                    let previous_pending = previous["pending"].as_array().unwrap();
                    let pending = state["pending"].as_array().unwrap();
                    assert_eq!(
                        &pending[..previous_pending.len()],
                        previous_pending.as_slice()
                    );
                    assert_eq!(pending.last(), accepted.last());
                }
                if result["refused"].is_null() && op != "receipt" {
                    assert_eq!(
                        state["effect_count"], previous["effect_count"],
                        "{} step {index} effect count",
                        case["id"]
                    );
                }
            }
        }
    }
    assert!(refused_steps >= 10, "fixture exercises refusal paths");
    assert!(confirmed_steps >= 5, "fixture exercises confirmed receipts");
}

#[test]
fn mutated_owner_receipts_and_boolean_generations_are_refused() {
    let mut trace = MediaOwnerTrace::new("owner-A", "encoder-A", "sink-A").unwrap();
    let (delta, queued) = trace.enqueue("pause", Value::Bool(true));
    assert_eq!(queued.accepted, vec![1]);
    let delta = delta.unwrap();
    let before = trace.state.clone();

    // Mutated delta payload cannot consume the queued delta.
    let altered = Delta {
        operation: "seek".to_string(),
        value: json!(12000),
        ..delta.clone()
    };
    let refused = trace.owner_receipt(
        &altered,
        "owner-A",
        Some(1),
        "encoder-A",
        Some(1),
        "sink-A",
        Some(1),
        Some("paused"),
    );
    assert_eq!(
        refused.refused.as_deref(),
        Some("stale_or_unbound_owner_receipt")
    );
    assert_eq!(trace.state, before);

    // Wrong owner, encoder or destination cannot confirm.
    for (owner, generator) in [("owner-B", Some(1)), ("owner-A", None)] {
        let refused = trace.owner_receipt(
            &delta,
            owner,
            generator,
            "encoder-A",
            Some(1),
            "sink-A",
            Some(1),
            Some("paused"),
        );
        assert_eq!(
            refused.refused.as_deref(),
            Some("stale_or_unbound_owner_receipt")
        );
    }
    assert_eq!(trace.state, before);

    // Invalid confirmed-state values are refused before state changes.
    for state_value in [Some("buffering"), Some(""), None] {
        let refused = trace.owner_receipt(
            &delta,
            "owner-A",
            Some(1),
            "encoder-A",
            Some(1),
            "sink-A",
            Some(1),
            state_value,
        );
        assert_eq!(
            refused.refused.as_deref(),
            Some("invalid_owner_receipt_state")
        );
    }
    assert_eq!(trace.state, before);

    // The exact queued delta is consumed once by a current owner receipt.
    let confirmed = trace.owner_receipt(
        &delta,
        "owner-A",
        Some(1),
        "encoder-A",
        Some(1),
        "sink-A",
        Some(1),
        Some("paused"),
    );
    assert!(confirmed.confirmed);
    assert_eq!(trace.state.confirmed_state, "paused");
    assert_eq!(trace.state.playing, Some(false));
    assert_eq!(trace.state.effect_count, 1);
    assert!(trace.state.pending.is_empty());
    // Replay of the same receipt is refused and does not increment effects.
    let replayed = trace.owner_receipt(
        &delta,
        "owner-A",
        Some(1),
        "encoder-A",
        Some(1),
        "sink-A",
        Some(1),
        Some("paused"),
    );
    assert_eq!(
        replayed.refused.as_deref(),
        Some("stale_or_unbound_owner_receipt")
    );
    assert_eq!(trace.state.effect_count, 1);

    // Boolean generations cannot bind or confirm.
    let mut trace = MediaOwnerTrace::new("owner-A", "encoder-A", "sink-A").unwrap();
    let (delta, _) = trace.enqueue("pause", Value::Bool(true));
    let delta = delta.unwrap();
    assert_eq!(trace.state.owner.generation, 1);
    let refused = trace.owner_receipt(
        &delta,
        "owner-A",
        None,
        "encoder-A",
        Some(1),
        "sink-A",
        Some(1),
        Some("paused"),
    );
    assert_eq!(
        refused.refused.as_deref(),
        Some("stale_or_unbound_owner_receipt")
    );
    assert_eq!(trace.state.effect_count, 0);
}
