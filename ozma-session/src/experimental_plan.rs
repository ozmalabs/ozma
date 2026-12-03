// SPDX-License-Identifier: AGPL-3.0-only
//! Experimental C1 JSON contracts and deterministic fixture checks.
//! These checks do not admit a session or issue a grant.

use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use ozma_aperture::Receipt;
use ozma_protocol::{DisplayId, Permission, PermissionSet, SessionId, SessionSpec, SessionState};
use serde::{Deserialize, Serialize};

pub const PLAN_VERSION: &str = "ozma-core-plan-experimental-1";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceRef {
    pub scope: String,
    pub resource_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorRef {
    pub resource: ResourceRef,
    pub connector_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortDirection {
    Source,
    Sink,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DirectionalPort {
    pub connector: ConnectorRef,
    pub port_id: String,
    pub direction: PortDirection,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppInstanceRef {
    pub app_id: String,
    pub host: ResourceRef,
    pub instance_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRef {
    pub instance: AppInstanceRef,
    pub window_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationBinding {
    pub window: WindowRef,
    pub binding_id: String,
    pub receiver: ResourceRef,
    pub display_id: DisplayId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InteractionEndpoint {
    pub resource: ResourceRef,
    pub endpoint_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub source: String,
    pub scope: String,
    pub status: EvidenceStatus,
    pub observed_at: DateTime<Utc>,
    pub max_age_seconds: u32,
    pub revision: Option<String>,
}

impl Evidence {
    fn problem(&self, scope: &str, now: DateTime<Utc>) -> Option<&'static str> {
        if self.scope != scope || self.source.trim().is_empty() {
            return Some("Missing evidence from the required scope and source.");
        }
        match self.status {
            EvidenceStatus::Partial => return Some("Observation is partial."),
            EvidenceStatus::Unavailable => return Some("Observation is unavailable."),
            EvidenceStatus::Complete => {}
        }
        let age = now - self.observed_at;
        if age < TimeDelta::zero() {
            return Some("Observation is dated in the future.");
        }
        if age > TimeDelta::seconds(self.max_age_seconds.into()) {
            return Some("Observation is stale.");
        }
        None
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Residual {
    pub requirement: String,
    pub reason: String,
    pub recourse: String,
}

impl Residual {
    fn new(requirement: &str, reason: &str, recourse: &str) -> Self {
        Self {
            requirement: requirement.into(),
            reason: reason.into(),
            recourse: recourse.into(),
        }
    }
}

/// Catalog applicability is separate from executable capability evidence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelObservation {
    pub resource: ResourceRef,
    pub candidates: BTreeSet<String>,
    pub evidence: Evidence,
}

impl ModelObservation {
    pub fn unique_candidate(&self, now: DateTime<Utc>) -> Result<&str, Residual> {
        let reason = self.evidence.problem(&self.resource.scope, now);
        if let (None, Some(candidate), 1) = (reason, self.candidates.first(), self.candidates.len())
        {
            if !candidate.trim().is_empty() {
                return Ok(candidate);
            }
        }
        Err(Residual::new(
            "model_identity",
            reason.unwrap_or("Model match is missing or ambiguous."),
            "Obtain an observation that distinguishes the applicable models.",
        ))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderFinding {
    Executable { provider_id: String },
    Unsupported { provider_id: String },
}

/// A finding for a bound resource and operation, supplied by a trusted
/// observer. A catalog model match cannot substitute for a provider finding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityObservation {
    pub target: ResourceRef,
    pub capability: String,
    pub finding: ProviderFinding,
    pub evidence: Evidence,
}

impl CapabilityObservation {
    /// Only checks provider evidence; executable support grants no authority.
    pub fn check(&self, now: DateTime<Utc>) -> Result<(), &'static str> {
        if let Some(reason) = self.evidence.problem(&self.target.scope, now) {
            return Err(reason);
        }
        match &self.finding {
            ProviderFinding::Executable { provider_id } if !provider_id.trim().is_empty() => Ok(()),
            ProviderFinding::Unsupported { provider_id } if !provider_id.trim().is_empty() => {
                Err("Bound provider does not support the required capability.")
            }
            _ => Err("Missing bound provider identity."),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub id: String,
    pub capability: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Alternative {
    pub id: String,
    pub target: ResourceRef,
    pub route_id: String,
    pub interaction: Option<InteractionEndpoint>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: String,
    pub request_id: String,
    pub plan_id: String,
    pub scope: String,
    pub observation: Evidence,
    pub valid_from: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub requirements: Vec<Requirement>,
    pub required_grants: PermissionSet,
    /// Preference order, with no implicit permission to use a fallback.
    pub alternatives: Vec<Alternative>,
}

/// Trusted inputs from C2's normal request, target binding and admission path.
/// A plan or fixture must never be used as the source of these facts.
pub struct CandidateCheck<'a> {
    pub request_id: &'a str,
    pub target: &'a ResourceRef,
    pub route_id: &'a str,
    pub interaction: Option<&'a InteractionEndpoint>,
    pub observation: &'a Evidence,
    pub capabilities: &'a [CapabilityObservation],
    pub session_spec: &'a SessionSpec,
    /// Candidate's target-local grant after applying the approved ceiling.
    pub grants: &'a PermissionSet,
}

impl Plan {
    pub fn alternative(&self, id: &str) -> Result<&Alternative, &'static str> {
        let has_control = self.required_grants.contains(Permission::Control);
        if self.version != PLAN_VERSION
            || [self.request_id.as_str(), &self.plan_id, &self.scope]
                .iter()
                .any(|id| id.trim().is_empty())
            || self.observation.scope != self.scope
            || self
                .observation
                .revision
                .as_deref()
                .is_none_or(|r| r.trim().is_empty())
            || self.valid_from >= self.expires_at
            || self.requirements.is_empty()
            || self.alternatives.is_empty()
            || !self.required_grants.contains(Permission::View)
        {
            return Err("Invalid plan envelope.");
        }
        let mut requirement_ids = BTreeSet::new();
        for requirement in &self.requirements {
            if requirement.id.trim().is_empty()
                || requirement.capability.trim().is_empty()
                || !requirement_ids.insert(&requirement.id)
            {
                return Err("Invalid or duplicate requirement.");
            }
        }
        let mut alternative_ids = BTreeSet::new();
        for alternative in &self.alternatives {
            if alternative.id.trim().is_empty()
                || alternative.route_id.trim().is_empty()
                || !alternative_ids.insert(&alternative.id)
                || alternative.target.resource_id.trim().is_empty()
                || alternative.target.scope != self.scope
                || alternative.interaction.is_some() != has_control
                || alternative.interaction.as_ref().is_some_and(|endpoint| {
                    endpoint.resource.scope != self.scope
                        || endpoint.resource.resource_id.trim().is_empty()
                        || endpoint.endpoint_id.trim().is_empty()
                })
            {
                return Err("Invalid, out-of-scope, or duplicate alternative.");
            }
        }
        self.alternatives
            .iter()
            .find(|alternative| alternative.id == id)
            .ok_or("Alternative was not in the plan.")
    }

    /// Check one explicitly approved candidate. Empty residuals mean only that
    /// these fixture checks passed; target-local policy and consent still apply.
    pub fn check_candidate(
        &self,
        alternative_id: &str,
        current: &CandidateCheck<'_>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Residual>, &'static str> {
        let alternative = self.alternative(alternative_id)?;
        let mut residuals = Vec::new();
        let mut plan_residual = |reason| {
            residuals.push(Residual::new(
                "plan",
                reason,
                "Refresh and approve a new plan.",
            ));
        };
        if self.request_id != current.request_id {
            plan_residual("Plan belongs to a different request.");
        }
        if &alternative.target != current.target
            || alternative.route_id != current.route_id
            || alternative.interaction.as_ref() != current.interaction
        {
            plan_residual("Target, route, or interaction binding changed.");
        }
        if now < self.valid_from || now >= self.expires_at {
            plan_residual("Plan is outside its validity period.");
        }
        if let Some(reason) = self
            .observation
            .problem(&self.scope, now)
            .or_else(|| current.observation.problem(&self.scope, now))
        {
            plan_residual(reason);
        } else if current.observation.source != self.observation.source
            || current.observation.revision != self.observation.revision
        {
            plan_residual("Observation source or revision changed.");
        }
        if current.session_spec.required_permissions() != self.required_grants {
            residuals.push(Residual::new(
                "session_permissions",
                "Session request does not match the approved permissions.",
                "Rebuild the session request from the approved plan or replan.",
            ));
        }
        for permission in self.required_grants.missing_from(current.grants) {
            residuals.push(Residual::new(
                &permission.to_string(),
                "Target-local policy has not granted this permission.",
                "Request approval at the target or approve a plan with narrower permissions.",
            ));
        }
        for permission in current.grants.missing_from(&self.required_grants) {
            residuals.push(Residual::new(
                &permission.to_string(),
                "Target-local grant exceeds the approved permissions.",
                "Narrow the grant to the approved plan permissions.",
            ));
        }
        for requirement in &self.requirements {
            let mut findings = current.capabilities.iter().filter(|finding| {
                finding.target == alternative.target && finding.capability == requirement.capability
            });
            let reason = match (findings.next(), findings.next()) {
                (Some(finding), None) => finding.check(now).err(),
                _ => Some("Missing or conflicting provider evidence for this capability."),
            };
            if let Some(reason) = reason {
                residuals.push(Residual::new(
                    &requirement.id,
                    reason,
                    "Verify a supporting provider or approve another plan that meets the requirement.",
                ));
            }
        }
        Ok(residuals)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    /// Receipt of a command; does not prove the requested effect.
    Acknowledged,
    /// A probe or readback for this requirement on this session and alternative.
    Verified { evidence: Evidence },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveOutcome {
    pub requirement: String,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Feedback {
    pub request_id: String,
    pub plan_id: String,
    pub alternative_id: String,
    pub session_id: SessionId,
    pub session_state: SessionState,
    /// Preserve the target's existing Aperture policy receipt when available.
    pub policy_receipt: Option<Receipt>,
    pub outcomes: Vec<EffectiveOutcome>,
}

/// Correlation supplied by admission, not by the reported feedback.
pub struct AdmittedCandidate<'a> {
    pub alternative_id: &'a str,
    pub session_id: &'a SessionId,
    pub admitted_at: DateTime<Utc>,
}

impl Feedback {
    /// Validate correlated feedback from a trusted observer. Lifecycle state and
    /// Aperture policy receipts never substitute for an effect probe.
    pub fn verification_residuals(
        &self,
        plan: &Plan,
        admitted: &AdmittedCandidate<'_>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Residual>, &'static str> {
        let alternative = plan.alternative(admitted.alternative_id)?;
        if self.request_id != plan.request_id
            || self.plan_id != plan.plan_id
            || self.alternative_id != admitted.alternative_id
            || &self.session_id != admitted.session_id
        {
            return Err("Feedback does not match the admitted session and plan.");
        }
        let mut seen = BTreeSet::new();
        for outcome in &self.outcomes {
            if !seen.insert(&outcome.requirement)
                || !plan
                    .requirements
                    .iter()
                    .any(|req| req.id == outcome.requirement)
            {
                return Err("Unknown or duplicate outcome requirement.");
            }
        }
        let mut residuals = Vec::new();
        for requirement in &plan.requirements {
            let outcome = self
                .outcomes
                .iter()
                .find(|item| item.requirement == requirement.id);
            let reason = match outcome.map(|item| &item.outcome) {
                Some(Outcome::Verified { evidence })
                    if evidence.observed_at < admitted.admitted_at =>
                {
                    Some("Effect evidence predates admission.")
                }
                Some(Outcome::Verified { evidence }) => {
                    evidence.problem(&alternative.target.scope, now)
                }
                Some(Outcome::Acknowledged) => {
                    Some("Command acknowledged without effect evidence.")
                }
                None => Some("Missing effect evidence."),
            };
            if let Some(reason) = reason {
                residuals.push(Residual::new(
                    &requirement.id,
                    reason,
                    "Probe the effect on the selected alternative and admitted session.",
                ));
            }
        }
        Ok(residuals)
    }
}
