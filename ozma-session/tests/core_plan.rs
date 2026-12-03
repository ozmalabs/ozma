// SPDX-License-Identifier: AGPL-3.0-only
use chrono::{DateTime, Utc};
use ozma_protocol::{Permission, PermissionSet, SessionId, SessionSpec};
use ozma_session::experimental_plan::*;
use serde::Deserialize;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../tests/fixtures/core-plan/c1.json");

#[derive(Deserialize)]
struct Expected {
    ambiguous_model: Residual,
    partial: Residual,
    stale: Residual,
    missing_control: Residual,
    unsupported: Residual,
    acknowledged: Residual,
}

#[derive(Deserialize)]
struct Fixture {
    format: String,
    now: DateTime<Utc>,
    ports: [DirectionalPort; 2],
    bindings: [PresentationBinding; 3],
    model: ModelObservation,
    preview_plan: Plan,
    control_plan: Plan,
    preview_spec: SessionSpec,
    control_spec: SessionSpec,
    capabilities: Vec<CapabilityObservation>,
    partial_observation: Evidence,
    stale_observation: Evidence,
    admitted_at: DateTime<Utc>,
    feedback: [Feedback; 2],
    expected: Expected,
}

fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE).unwrap()
}

impl Fixture {
    fn current<'a>(
        &'a self,
        plan: &'a Plan,
        spec: &'a SessionSpec,
        grants: &'a PermissionSet,
    ) -> CandidateCheck<'a> {
        let selected = plan.alternative("selected").unwrap();
        CandidateCheck {
            request_id: &plan.request_id,
            target: &selected.target,
            route_id: &selected.route_id,
            interaction: selected.interaction.as_ref(),
            observation: &plan.observation,
            capabilities: &self.capabilities,
            session_spec: spec,
            grants,
        }
    }
}

#[test]
fn json_preserves_order_and_existing_identity_vocabulary() {
    let f = fixture();
    assert_eq!(f.format, "ozma-core-fixtures-experimental-1");
    let json: Value = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(serde_json::to_value(&f.ports).unwrap(), json["ports"]);
    assert_eq!(serde_json::to_value(&f.bindings).unwrap(), json["bindings"]);
    assert_eq!(
        serde_json::to_value(&f.preview_plan).unwrap(),
        json["preview_plan"]
    );
    assert_eq!(serde_json::to_value(&f.feedback).unwrap(), json["feedback"]);
    assert_eq!(f.preview_plan.alternatives[0].id, "selected");
    assert_eq!(f.preview_plan.alternatives[1].id, "fallback");
    let [source, sink] = f.ports;
    assert_eq!(source.connector, sink.connector);
    assert_ne!(source.port_id, sink.port_id);
    assert_eq!(source.direction, PortDirection::Source);
    assert_eq!(sink.direction, PortDirection::Sink);
    let [first, second, rebound] = f.bindings;
    assert_eq!(first.window.instance.app_id, second.window.instance.app_id);
    assert_eq!(first.window.window_id, second.window.window_id);
    assert_ne!(first.window, second.window);
    assert_eq!(first.window, rebound.window);
    assert_ne!(first.binding_id, rebound.binding_id);
    assert_ne!(first.receiver, rebound.receiver);
}

#[test]
fn preview_and_control_use_runtime_permissions_and_provider_evidence() {
    let f = fixture();
    let view = [Permission::View].into_iter().collect();
    let control = [Permission::View, Permission::Control]
        .into_iter()
        .collect();
    let mut current = f.current(&f.preview_plan, &f.preview_spec, &view);
    assert!(!f.preview_plan.required_grants.contains(Permission::Control));
    assert!(current.interaction.is_none());
    assert!(f
        .preview_plan
        .check_candidate("selected", &current, f.now)
        .unwrap()
        .is_empty());
    current.grants = &control;
    assert_eq!(
        f.preview_plan
            .check_candidate("selected", &current, f.now)
            .unwrap()[0]
            .reason,
        "Target-local grant exceeds the approved permissions."
    );
    current.grants = &view;
    current.session_spec = &f.control_spec;
    assert_eq!(
        f.preview_plan
            .check_candidate("selected", &current, f.now)
            .unwrap()[0]
            .requirement,
        "session_permissions"
    );

    let mut current = f.current(&f.control_plan, &f.control_spec, &view);
    assert!(current.interaction.is_some());
    assert_eq!(
        f.control_plan
            .check_candidate("selected", &current, f.now)
            .unwrap(),
        [
            f.expected.missing_control.clone(),
            f.expected.unsupported.clone()
        ]
    );
    current.grants = &control;
    assert_eq!(
        f.control_plan
            .check_candidate("selected", &current, f.now)
            .unwrap(),
        std::slice::from_ref(&f.expected.unsupported)
    );
    let mut qualified = f.capabilities.clone();
    qualified[1].finding = ProviderFinding::Executable {
        provider_id: "fixture:keyboard".into(),
    };
    current.capabilities = &qualified;
    assert!(f
        .control_plan
        .check_candidate("selected", &current, f.now)
        .unwrap()
        .is_empty());
}

#[test]
fn partial_stale_changed_or_expired_plans_require_replanning() {
    let f = fixture();
    let plan = &f.preview_plan;
    let mut current = f.current(plan, &f.preview_spec, &plan.required_grants);
    current.observation = &f.partial_observation;
    assert_eq!(
        plan.check_candidate("selected", &current, f.now).unwrap(),
        std::slice::from_ref(&f.expected.partial)
    );
    current.observation = &f.stale_observation;
    assert_eq!(
        plan.check_candidate("selected", &current, f.now).unwrap(),
        std::slice::from_ref(&f.expected.stale)
    );
    let mut changed = plan.observation.clone();
    changed.revision = Some("graph:8".into());
    current.observation = &changed;
    assert_eq!(
        plan.check_candidate("selected", &current, f.now).unwrap()[0].reason,
        "Observation source or revision changed."
    );
    current.observation = &plan.observation;
    assert_eq!(
        plan.check_candidate("selected", &current, plan.expires_at)
            .unwrap()[0]
            .reason,
        "Plan is outside its validity period."
    );
    current.route_id = "changed";
    assert_eq!(
        plan.check_candidate("selected", &current, f.now).unwrap()[0].reason,
        "Target, route, or interaction binding changed."
    );
    assert!(plan.check_candidate("unlisted", &current, f.now).is_err());
    assert_eq!(
        plan.check_candidate("fallback", &current, f.now).unwrap()[0].reason,
        "Target, route, or interaction binding changed."
    );
}

#[test]
fn ambiguous_or_even_unique_model_match_cannot_replace_bound_provider() {
    let mut f = fixture();
    assert_eq!(
        f.model.unique_candidate(f.now),
        Err(f.expected.ambiguous_model.clone())
    );
    f.model.candidates = ["model:a".to_owned()].into_iter().collect();
    assert_eq!(f.model.unique_candidate(f.now), Ok("model:a"));
    let plan = &f.preview_plan;
    let mut current = f.current(plan, &f.preview_spec, &plan.required_grants);
    current.capabilities = &[];
    assert_eq!(
        plan.check_candidate("selected", &current, f.now).unwrap()[0].requirement,
        "picture"
    );
}

#[test]
fn only_correlated_fresh_effect_evidence_verifies_an_outcome() {
    let f = fixture();
    let session_id = SessionId::new("session:preview");
    let admitted = AdmittedCandidate {
        alternative_id: "selected",
        session_id: &session_id,
        admitted_at: f.admitted_at,
    };
    let [acknowledged, mut verified] = f.feedback;
    let plan = &f.preview_plan;
    assert_eq!(
        acknowledged
            .verification_residuals(plan, &admitted, f.now)
            .unwrap(),
        [f.expected.acknowledged]
    );
    assert!(verified
        .verification_residuals(plan, &admitted, f.now)
        .unwrap()
        .is_empty());
    let late_admission = AdmittedCandidate {
        admitted_at: f.now,
        ..admitted
    };
    assert_eq!(
        verified
            .verification_residuals(plan, &late_admission, f.now)
            .unwrap()[0]
            .reason,
        "Effect evidence predates admission."
    );
    verified.session_id = SessionId::new("session:other");
    assert!(verified
        .verification_residuals(plan, &admitted, f.now)
        .is_err());
}

#[test]
fn rejects_unknown_fields_and_out_of_scope_alternatives() {
    let mut json: Value = serde_json::from_str(FIXTURE).unwrap();
    let plan = &mut json["preview_plan"];
    plan["alternatives"][1]["target"]["scope"] = "other-scope".into();
    let parsed: Plan = serde_json::from_value(plan.clone()).unwrap();
    assert!(parsed.alternative("selected").is_err());
    plan["unhandled_constraint"] = true.into();
    assert!(serde_json::from_value::<Plan>(plan.clone()).is_err());
}
