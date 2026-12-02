// SPDX-License-Identifier: AGPL-3.0-only
//! Pure, read-only preview of experimental saved-route relay reconciliation.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::preflight::{
    AudioIntentPreflight, AudioRoutePreflightStatus, ExperimentalRelayEligibility,
};
use crate::routing_store::AudioIntentDocument;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioReconciliationAction {
    WouldStart,
    WouldStop,
    Unchanged,
    Blocked,
}

/// Minimal current-relay data required by the pure preview evaluator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRelayReconciliationObservation {
    pub relay_id: String,
    pub saved_route_id: Option<String>,
    pub origin: String,
    pub target_process_id: u32,
    pub endpoint_id: String,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRouteReconciliationDecision {
    pub saved_route_id: String,
    pub opted_in: bool,
    pub action: AudioReconciliationAction,
    pub detail: String,
    pub preflight_status: Option<AudioRoutePreflightStatus>,
    pub relay_eligibility: Option<ExperimentalRelayEligibility>,
    pub target_process_id: Option<u32>,
    /// Stable endpoint identity used for display and preflight matching.
    pub endpoint_id: Option<String>,
    /// Current backend object handle used by the transient renderer.
    pub endpoint_backend_object_id: Option<String>,
    pub associated_relays: Vec<AudioRelayReconciliationObservation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOrphanedRelayDecision {
    pub saved_route_id: String,
    pub relay_id: String,
    pub target_process_id: u32,
    pub endpoint_id: String,
    pub relay_status: String,
    pub origin: String,
    pub action: AudioReconciliationAction,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioReconciliationPreview {
    pub experimental: bool,
    pub automatic_reconciliation_enabled: bool,
    pub applies_routes: bool,
    pub routes: Vec<AudioRouteReconciliationDecision>,
    pub orphaned_relays: Vec<AudioOrphanedRelayDecision>,
}

/// Compare saved route intent and fresh preflight with current relay state.
/// This function performs no backend calls and has no worker side effects.
pub fn preview_audio_route_reconciliation(
    document: &AudioIntentDocument,
    preflight: &AudioIntentPreflight,
    relays: &[AudioRelayReconciliationObservation],
    max_active_relays: usize,
) -> AudioReconciliationPreview {
    let route_ids = document
        .routes
        .iter()
        .map(|route| route.id.clone())
        .collect::<HashSet<_>>();
    let active_relay_count = relays.iter().filter(|relay| is_active(relay)).count();

    let routes = document
        .routes
        .iter()
        .map(|saved_route| {
            let associated = relays
                .iter()
                .filter(|relay| relay.saved_route_id.as_deref() == Some(saved_route.id.as_str()))
                .collect::<Vec<_>>();
            let mut decision = AudioRouteReconciliationDecision {
                saved_route_id: saved_route.id.clone(),
                opted_in: saved_route.experimental_auto_reconcile,
                action: AudioReconciliationAction::Blocked,
                detail: String::new(),
                preflight_status: None,
                relay_eligibility: None,
                target_process_id: None,
                endpoint_id: None,
                endpoint_backend_object_id: None,
                associated_relays: associated
                    .iter()
                    .map(|relay| (**relay).clone())
                    .collect(),
            };

            let matching_preflight = preflight
                .routes
                .iter()
                .filter(|route| route.route_id == saved_route.id)
                .collect::<Vec<_>>();
            if matching_preflight.len() != 1 {
                decision.detail =
                    "fresh preflight did not resolve exactly one row for this saved route".to_owned();
                return decision;
            }
            let route = matching_preflight[0];
            decision.preflight_status = Some(route.status);
            decision.relay_eligibility = Some(route.experimental_relay_eligibility);
            decision.target_process_id = route.process_id;
            decision.endpoint_id = route.endpoint_id.clone();
            decision.endpoint_backend_object_id = route.endpoint_backend_object_id.clone();

            if route.inventory_truncated {
                decision.detail =
                    "route inventory is truncated; block starts and stops until a complete snapshot is available"
                        .to_owned();
                return decision;
            }

            let active_associated = associated
                .iter()
                .copied()
                .filter(|relay| is_active(relay) && relay.origin == "automatic")
                .collect::<Vec<_>>();
            if active_associated.iter().any(|relay| !known_active_state(relay)) {
                decision.detail =
                    "an associated relay has an unrecognized active state; preview is blocked".to_owned();
                return decision;
            }
            if !saved_route.enabled || !saved_route.experimental_auto_reconcile {
                decision.action = if active_associated.is_empty() {
                    AudioReconciliationAction::Unchanged
                } else {
                    AudioReconciliationAction::WouldStop
                };
                decision.detail = if !saved_route.experimental_auto_reconcile {
                    if active_associated.is_empty() {
                        "automatic reconciliation is not opted in and has no associated automatic relay".to_owned()
                    } else {
                        "automatic reconciliation was opted out; stop its associated relay".to_owned()
                    }
                } else if active_associated.is_empty() {
                    "saved route is disabled and has no active associated automatic relay".to_owned()
                } else {
                    "saved route is disabled while its automatic relay is active".to_owned()
                };
                return decision;
            }

            if route.experimental_relay_eligibility != ExperimentalRelayEligibility::Eligible {
                if route.experimental_relay_eligibility
                    == ExperimentalRelayEligibility::Unavailable
                {
                    decision.detail = format!(
                        "fresh inventory or relay capability is incomplete: {}",
                        route.experimental_relay_detail
                    );
                    return decision;
                }
                decision.action = if active_associated.is_empty() {
                    AudioReconciliationAction::Blocked
                } else {
                    AudioReconciliationAction::WouldStop
                };
                decision.detail = if active_associated.is_empty() {
                    format!(
                        "route is not eligible to start an experimental relay: {}",
                        route.experimental_relay_detail
                    )
                } else {
                    format!(
                        "route is no longer eligible while an associated relay is active: {}",
                        route.experimental_relay_detail
                    )
                };
                return decision;
            }

            let (Some(process_id), Some(endpoint_backend_object_id)) =
                (route.process_id, route.endpoint_backend_object_id.as_deref())
            else {
                decision.detail =
                    "eligible preflight did not include a process and endpoint target".to_owned();
                return decision;
            };

            if associated
                .iter()
                .any(|relay| is_active(relay) && relay.origin == "manual")
            {
                decision.action = if active_associated.is_empty() {
                    AudioReconciliationAction::Blocked
                } else {
                    AudioReconciliationAction::WouldStop
                };
                decision.detail = if active_associated.is_empty() {
                    "an active manual relay is associated with this saved route; keep it and block automatic start".to_owned()
                } else {
                    "an active manual relay is associated with this saved route; stop the automatic relay first, then remain blocked".to_owned()
                };
                return decision;
            }

            if active_associated.len() > 1 {
                decision.action = AudioReconciliationAction::WouldStop;
                decision.detail =
                    "multiple active relays are associated with this saved route".to_owned();
                return decision;
            }
            if let Some(relay) = active_associated.first() {
                if relay.target_process_id == process_id
                    && relay.endpoint_id.as_str() == endpoint_backend_object_id
                {
                    decision.action = AudioReconciliationAction::Unchanged;
                    decision.detail =
                        "one active associated relay matches the fresh process and endpoint".to_owned();
                } else {
                    decision.action = AudioReconciliationAction::WouldStop;
                    decision.detail =
                        "active associated relay targets a different process or endpoint; stop it before considering a replacement".to_owned();
                }
                return decision;
            }

            if relays.iter().any(|relay| {
                is_active(relay)
                    && (relay.saved_route_id.as_deref() != Some(saved_route.id.as_str())
                        || relay.origin != "automatic")
                    && relay.target_process_id == process_id
            }) {
                let conflict = relays.iter().find(|relay| {
                    is_active(relay)
                        && (relay.saved_route_id.as_deref() != Some(saved_route.id.as_str())
                            || relay.origin != "automatic")
                        && relay.target_process_id == process_id
                });
                decision.detail = conflict.map_or_else(
                    || "another active relay already uses this transient PID".to_owned(),
                    |relay| {
                        format!(
                            "relay {} already uses this transient PID (saved route {:?}, endpoint {})",
                            relay.relay_id, relay.saved_route_id, relay.endpoint_id
                        )
                    },
                );
                return decision;
            }
            if active_relay_count >= max_active_relays {
                decision.detail = format!(
                    "active relay limit is reached ({max_active_relays}); active relay IDs: {}",
                    relays
                        .iter()
                        .filter(|relay| is_active(relay))
                        .map(|relay| relay.relay_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                return decision;
            }
            decision.action = AudioReconciliationAction::WouldStart;
            decision.detail =
                "fresh preflight is eligible and no associated relay is active".to_owned();
            decision
        })
        .collect();

    let orphaned_relays = relays
        .iter()
        .filter_map(|relay| {
            let saved_route_id = relay.saved_route_id.as_deref()?;
            if route_ids.contains(saved_route_id) {
                return None;
            }
            let active = is_active(relay) && relay.origin == "automatic";
            let recognized = !active || known_active_state(relay);
            Some(AudioOrphanedRelayDecision {
                saved_route_id: saved_route_id.to_owned(),
                relay_id: relay.relay_id.clone(),
                target_process_id: relay.target_process_id,
                endpoint_id: relay.endpoint_id.clone(),
                relay_status: relay.status.clone(),
                origin: relay.origin.clone(),
                action: if !recognized {
                    AudioReconciliationAction::Blocked
                } else if active {
                    AudioReconciliationAction::WouldStop
                } else {
                    AudioReconciliationAction::Unchanged
                },
                detail: if !recognized {
                    "orphaned relay has an unrecognized active state".to_owned()
                } else if active {
                    "associated saved route no longer exists; stop this relay".to_owned()
                } else {
                    "associated saved route no longer exists, but relay is already terminal".to_owned()
                },
            })
        })
        .collect();

    AudioReconciliationPreview {
        experimental: true,
        automatic_reconciliation_enabled: document
            .routes
            .iter()
            .any(|route| route.enabled && route.experimental_auto_reconcile),
        applies_routes: false,
        routes,
        orphaned_relays,
    }
}

fn is_active(relay: &AudioRelayReconciliationObservation) -> bool {
    relay.status != "stopped" && relay.status != "failed"
}

fn known_active_state(relay: &AudioRelayReconciliationObservation) -> bool {
    matches!(
        relay.status.as_str(),
        "experimental_starting"
            | "experimental_waiting_for_source_audio"
            | "experimental_waiting_for_render"
            | "experimental_rendering_unverified"
    )
}
