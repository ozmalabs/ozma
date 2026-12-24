// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native adapter trace execution and focused API assertions over the pinned
//! SDK I2 verifier.

use ozma_media_qualification::adapter::*;
use ozma_media_qualification::owner::{parse_media_binding, MediaBinding, MediaOwnerTrace};
use ozma_media_qualification::run_adapter_trace;
use ozma_media_qualification::sdk_interface_intent::Verdict;
use serde_json::json;

const ADAPTER_TRACE: &str = include_str!("../fixtures/adapter-trace.json");

fn initial_state() -> MediaOwnerTrace {
    MediaOwnerTrace::new("owner-A", "encoder-A", "sink-A").unwrap()
}

fn full_options() -> EvalOptions {
    EvalOptions {
        catalog_evidence: true,
        ..EvalOptions::default()
    }
}

#[test]
fn adapter_trace_executes_natively() {
    let outcome = run_adapter_trace(ADAPTER_TRACE);
    assert!(outcome.ok, "adapter trace errors: {:#?}", outcome.errors);
    assert!(
        outcome.cases >= 15,
        "unexpected case count {}",
        outcome.cases
    );
}

#[test]
fn run_adapter_trace_reports_invalid_json() {
    let outcome = run_adapter_trace("not json");
    assert!(!outcome.ok);
    assert_eq!(outcome.cases, 0);
    assert!(outcome.errors[0].contains("invalid JSON input"));
}

#[test]
fn embedded_real_declarations_match_pinned_identifiers() {
    let application = real_application();
    let intent = real_intent();
    let vocabulary = real_vocabulary();
    assert_eq!(application["schema"], "org.ozma.application/1");
    assert_eq!(application["app_id"], "org.ozma.media");
    assert_eq!(application["revision"], "media-app-r1");
    assert_eq!(intent["schema"], "org.ozma.interface-intent/1");
    assert_eq!(intent["application"]["revision"], application["revision"]);
    assert_eq!(intent["predicate_vocabulary"], vocabulary["schema"]);
    assert_eq!(vocabulary["predicates"].as_array().unwrap().len(), 6);
}

#[test]
fn authored_declaration_preflight_is_clean_and_preserves_semantics() {
    let intent = real_intent();
    let issues = scan_declaration(&intent, &real_vocabulary());
    assert!(issues.is_empty(), "{issues:?}");

    // No mandatory rule was stripped and grouping/accessibility semantics stay.
    assert_eq!(intent["rules"].as_array().unwrap().len(), 5);
    let rules = intent["rules"].as_array().unwrap();
    assert_eq!(
        rules
            .iter()
            .filter(|rule| rule["strength"] == "must")
            .count(),
        4
    );
    assert_eq!(
        rules
            .iter()
            .filter(|rule| rule["strength"] == "should")
            .count(),
        1
    );
    let catalog_group = intent["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["id"] == "group.catalog-navigation")
        .unwrap();
    assert_eq!(catalog_group["relations"], json!(["same-surface"]));
    let transport_group = intent["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["id"] == "group.transport")
        .unwrap();
    assert_eq!(
        transport_group["relations"],
        json!(["same-surface", "writer-exclusivity"])
    );
    let stop_rule = rules
        .iter()
        .find(|rule| rule["id"] == "rule.stop-reachable-with-status")
        .unwrap();
    assert_eq!(
        stop_rule["expression"]["all"][1]["arguments"]["modalities"],
        json!(["visual", "audible"])
    );
    let preference = rules
        .iter()
        .find(|rule| rule["id"] == "rule.transport-single-surface-preference")
        .unwrap();
    assert_eq!(
        preference["subjects"],
        json!([
            "control.resume",
            "control.play",
            "control.seek",
            "control.pause",
            "control.stop"
        ])
    );
    assert_eq!(
        intent["extensions"]["org.ozma.media/i2-compatibility"]["retained-unsupported-relations"]
            ["group.catalog-navigation"]["relation"],
        json!("affinity")
    );
}

#[test]
fn authored_declaration_valid_plan_is_admitted_by_pinned_sdk() {
    let state = initial_state();
    let outcome = evaluate_state(
        &real_intent(),
        &real_vocabulary(),
        &state.state,
        1,
        &full_options(),
    );
    assert_eq!(outcome.sdk_verdict, Verdict::Admitted);
    assert_eq!(outcome.verdict, AdapterVerdict::Admitted);
    assert_eq!(outcome.writer_count, 1);
    assert!(outcome.unsupported.is_empty());
    assert_eq!(outcome.resolution.rules.len(), 5);
    assert!(outcome
        .resolution
        .rules
        .iter()
        .all(|rule| { outcome_name(rule.outcome) == "satisfied" }));
}

#[test]
fn authored_declaration_rejects_bad_plans_and_missing_evidence() {
    let intent = real_intent();
    let vocab = real_vocabulary();
    let state = initial_state();
    let base = full_options();

    let without_catalog = evaluate_state(
        &intent,
        &vocab,
        &state.state,
        1,
        &EvalOptions {
            catalog_evidence: false,
            ..base.clone()
        },
    );
    assert_eq!(without_catalog.sdk_verdict, Verdict::Unknown);
    assert_eq!(without_catalog.verdict, AdapterVerdict::Unknown);

    let cases = [
        (
            PlanVariant::TwoWriters,
            Verdict::Conflict,
            AdapterVerdict::Refused,
            "multiple-writers",
        ),
        (
            PlanVariant::ZeroWriters,
            Verdict::Admitted,
            AdapterVerdict::Refused,
            "no-single-writer",
        ),
        (
            PlanVariant::SplitSurface,
            Verdict::Conflict,
            AdapterVerdict::Refused,
            "sdk-conflict",
        ),
        (
            PlanVariant::StaleGeneration,
            Verdict::Refused,
            AdapterVerdict::Refused,
            "stale-binding-generation",
        ),
        (
            PlanVariant::UnknownSurface,
            Verdict::Conflict,
            AdapterVerdict::Refused,
            "unavailable-or-unknown-surface",
        ),
    ];
    for (plan, expected_sdk, expected_adapter, reason) in cases {
        let outcome = evaluate_state(
            &intent,
            &vocab,
            &state.state,
            1,
            &EvalOptions {
                plan,
                ..base.clone()
            },
        );
        assert_eq!(outcome.sdk_verdict, expected_sdk, "plan {plan:?}");
        assert_eq!(outcome.verdict, expected_adapter, "plan {plan:?}");
        assert!(
            outcome.reasons.contains(&reason.to_owned()),
            "{:?}",
            outcome.reasons
        );
    }

    let stop_nonzero = evaluate_state(
        &intent,
        &vocab,
        &state.state,
        1,
        &EvalOptions {
            stop_actions: 1,
            ..base.clone()
        },
    );
    assert_eq!(stop_nonzero.sdk_verdict, Verdict::Unknown);
    assert_eq!(stop_nonzero.verdict, AdapterVerdict::Refused);
    assert!(stop_nonzero
        .reasons
        .contains(&"stop-zero-step-nonzero".to_owned()));

    let feedback_missing = evaluate_state(
        &intent,
        &vocab,
        &state.state,
        1,
        &EvalOptions {
            playback_feedback_missing: true,
            ..base.clone()
        },
    );
    assert_eq!(feedback_missing.sdk_verdict, Verdict::Unknown);
    assert_eq!(feedback_missing.verdict, AdapterVerdict::Unknown);

    let feedback_violated = evaluate_state(
        &intent,
        &vocab,
        &state.state,
        1,
        &EvalOptions {
            playback_feedback_violated: true,
            ..base.clone()
        },
    );
    assert_eq!(feedback_violated.sdk_verdict, Verdict::Conflict);
    assert_eq!(feedback_violated.verdict, AdapterVerdict::Refused);

    let budget = evaluate_state(
        &intent,
        &vocab,
        &state.state,
        1,
        &EvalOptions { budget: 0, ..base },
    );
    assert_eq!(budget.sdk_verdict, Verdict::BudgetExhausted);
    assert_eq!(budget.verdict, AdapterVerdict::BudgetExhausted);
}

#[test]
fn zero_writer_plan_is_admitted_by_sdk_but_refused_by_adapter() {
    let intent = real_intent();
    let vocab = real_vocabulary();
    let state = initial_state();
    let options = EvalOptions {
        plan: PlanVariant::ZeroWriters,
        ..full_options()
    };
    let outcome = evaluate_state(&intent, &vocab, &state.state, 1, &options);
    assert_eq!(outcome.sdk_verdict, Verdict::Admitted);
    assert_eq!(outcome.writer_count, 0);
    assert_eq!(outcome.verdict, AdapterVerdict::Refused);
    assert!(outcome.reasons.contains(&"no-single-writer".to_owned()));

    let resolved = resolve_plans(
        &intent,
        &vocab,
        &state.state,
        1,
        &[PlanVariant::ZeroWriters],
        &options,
        128,
    );
    assert_eq!(resolved.selected_index, Some(0));
    assert_eq!(resolved.sdk_verdict, Verdict::Admitted);
    assert_eq!(resolved.verdict, AdapterVerdict::Refused);
    assert!(resolved.reasons.contains(&"no-single-writer".to_owned()));
}

#[test]
fn resolve_candidates_is_stable_and_adapter_refuses_without_single_writer() {
    let intent = real_intent();
    let vocab = real_vocabulary();
    let state = initial_state();
    let options = full_options();
    let forward = resolve_plans(
        &intent,
        &vocab,
        &state.state,
        1,
        &[PlanVariant::TwoWriters, PlanVariant::Canonical],
        &options,
        128,
    );
    let reverse = resolve_plans(
        &intent,
        &vocab,
        &state.state,
        1,
        &[PlanVariant::Canonical, PlanVariant::TwoWriters],
        &options,
        128,
    );
    assert_eq!(forward.selected_index, Some(1));
    assert_eq!(reverse.selected_index, Some(0));
    assert_eq!(forward.verdict, AdapterVerdict::Admitted);
    assert_eq!(reverse.verdict, AdapterVerdict::Admitted);
    assert_eq!(
        forward.candidate.result.bindings,
        reverse.candidate.result.bindings
    );

    let zero_selected = resolve_plans(
        &intent,
        &vocab,
        &state.state,
        1,
        &[
            PlanVariant::SplitSurface,
            PlanVariant::ZeroWriters,
            PlanVariant::Canonical,
        ],
        &options,
        128,
    );
    assert_eq!(zero_selected.selected_index, Some(1));
    assert_eq!(zero_selected.sdk_verdict, Verdict::Admitted);
    assert_eq!(zero_selected.verdict, AdapterVerdict::Refused);
}

#[test]
fn adapter_binding_generation_changes_only_on_binding_transitions() {
    let intent = real_intent();
    let vocab = real_vocabulary();
    let mut adapter = MediaAdapter::new("owner-A", "encoder-A", "sink-A").unwrap();
    assert_eq!(adapter.binding_generation, 1);

    let (delta, accepted) = adapter.enqueue("pause", json!(true));
    assert_eq!(accepted.accepted, vec![1]);
    assert_eq!(adapter.binding_generation, 1);
    let delta = delta.unwrap();

    // Refused feedback binding with a stale generation leaves both the state
    // and the snapshot binding generation unchanged.
    let before = adapter.state().clone();
    let refused = adapter.bind_feedback_raw(
        Some(MediaBinding::new("owner-A", 1)),
        Some(MediaBinding::new("wrong-encoder", 1)),
        Some(MediaBinding::new("sink-A", 1)),
    );
    assert_eq!(
        refused.refused.as_deref(),
        Some("stale_or_unbound_owner_feedback")
    );
    assert_eq!(adapter.binding_generation, 1);
    assert_eq!(adapter.state(), &before);

    // Encoder replacement bumps generation exactly once.
    let removed = adapter.remove_encoder(Some("software-encoder"));
    assert_eq!(removed.cancelled, vec![1]);
    assert_eq!(adapter.binding_generation, 2);
    assert_eq!(
        adapter.state().encoder,
        Some(MediaBinding::new("software-encoder", 2))
    );

    // A stale receipt is refused without bumping generation.
    let before = adapter.state().clone();
    let refused = adapter.owner_receipt_raw(
        &delta,
        Some(MediaBinding::new("owner-A", 1)),
        Some(MediaBinding::new("encoder-A", 1)),
        Some(MediaBinding::new("sink-A", 1)),
        &json!("paused"),
    );
    assert_eq!(
        refused.refused.as_deref(),
        Some("stale_or_unbound_owner_receipt")
    );
    assert_eq!(adapter.state(), &before);
    assert_eq!(adapter.binding_generation, 2);

    // Rebinding the exact current triple bumps once; it does not confirm.
    let rebound = adapter.bind_feedback_raw(
        Some(MediaBinding::new("owner-A", 1)),
        Some(MediaBinding::new("software-encoder", 2)),
        Some(MediaBinding::new("sink-A", 1)),
    );
    assert!(rebound.feedback_bound);
    assert_eq!(adapter.binding_generation, 3);
    assert_eq!(adapter.state().confirmed_state, "unknown");

    let evaluated = adapter.evaluate(&full_options(), &intent, &vocab);
    assert_eq!(evaluated.sdk_verdict, Verdict::Unknown);
    assert_eq!(evaluated.verdict, AdapterVerdict::Unknown);
    assert!(evaluated
        .reasons
        .contains(&"owner-feedback-unconfirmed".to_owned()));

    let (fresh, accepted) = adapter.enqueue("pause", json!(true));
    assert_eq!(accepted.accepted, vec![2]);
    assert_eq!(adapter.binding_generation, 3);
    let fresh = fresh.unwrap();
    let confirmed = adapter.owner_receipt_raw(
        &fresh,
        Some(MediaBinding::new("owner-A", 1)),
        Some(MediaBinding::new("software-encoder", 2)),
        Some(MediaBinding::new("sink-A", 1)),
        &json!("paused"),
    );
    assert!(confirmed.confirmed);
    assert_eq!(adapter.binding_generation, 4);
    assert_eq!(adapter.state().effect_count, 1);
    let admitted = adapter.evaluate(&full_options(), &intent, &vocab);
    assert_eq!(admitted.sdk_verdict, Verdict::Admitted);
    assert_eq!(admitted.verdict, AdapterVerdict::Admitted);
}

#[test]
fn feedback_loss_is_refused_by_adapter_even_when_sdk_admits_inactive_rules() {
    let intent = real_intent();
    let vocab = real_vocabulary();
    let mut adapter = MediaAdapter::new("owner-A", "encoder-A", "sink-A").unwrap();
    let options = full_options();
    let withdrawn = adapter.withdraw_feedback();
    assert!(withdrawn.cancelled.is_empty());
    assert_eq!(adapter.binding_generation, 2);
    let evaluated = adapter.evaluate(&options, &intent, &vocab);
    assert_eq!(evaluated.sdk_verdict, Verdict::Admitted);
    assert_eq!(evaluated.verdict, AdapterVerdict::Refused);
    assert!(evaluated
        .reasons
        .contains(&"feedback-unavailable".to_owned()));
    assert!(evaluated.reasons.contains(&"sdk-admitted".to_owned()));
}

#[test]
fn diagnostic_mutations_are_held_conservatively_by_adapter() {
    let vocab = real_vocabulary();
    let state = initial_state();
    let options = full_options();
    let unsupported_predicate = fixture_intent("unsupported-predicate-any").unwrap();
    let outcome = evaluate_state(&unsupported_predicate, &vocab, &state.state, 1, &options);
    assert_eq!(outcome.sdk_verdict, Verdict::Admitted);
    assert_eq!(outcome.verdict, AdapterVerdict::Unknown);
    assert!(outcome
        .unsupported
        .iter()
        .any(|issue| { issue.kind == "unsupported-predicate" }));

    let group_subject = fixture_intent("sdk-rule-subject-group").unwrap();
    let outcome = evaluate_state(&group_subject, &vocab, &state.state, 1, &options);
    assert_eq!(outcome.sdk_verdict, Verdict::Refused);
    assert_eq!(outcome.verdict, AdapterVerdict::Refused);

    let vocabulary_mismatch = fixture_intent("declared-vocabulary-type-mismatch").unwrap();
    let outcome = evaluate_state(
        &vocabulary_mismatch,
        &vocab,
        &state.state,
        1,
        &EvalOptions {
            modalities_array: false,
            ..options
        },
    );
    assert_eq!(outcome.sdk_verdict, Verdict::Admitted);
    assert_eq!(outcome.verdict, AdapterVerdict::Unknown);
    assert!(outcome
        .unsupported
        .iter()
        .any(|issue| { issue.kind == "unsupported-predicate-argument" }));
}

#[test]
fn parse_media_binding_boolean_generation_is_refused_by_adapter() {
    assert!(parse_media_binding(&json!(["sink-A", true])).is_none());
    assert!(parse_media_binding(&json!(["sink-A", 1])).is_some());
}
