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
    WouldUpdateControls,
    Unchanged,
    Blocked,
}

/// Minimal current-relay data required by the pure preview evaluator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRelayReconciliationObservation {
    pub relay_id: String,
    pub capture_group_id: String,
    pub saved_route_id: Option<String>,
    pub origin: String,
    pub target_process_id: u32,
    pub endpoint_id: String,
    pub verified_application_id: Option<String>,
    pub gain_millidb: i32,
    pub muted: bool,
    pub channel_map: Option<Vec<u8>>,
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
    pub capture_group_id: String,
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
    let active_outputs = relays
        .iter()
        .filter(|relay| is_active(relay))
        .map(|relay| (relay.capture_group_id.clone(), relay.endpoint_id.clone()))
        .collect::<HashSet<_>>();
    let active_group_ids = active_outputs
        .iter()
        .map(|(group_id, _)| group_id.clone())
        .collect::<HashSet<_>>();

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
            let matching_verified_group = relays.iter().find(|relay| {
                is_active(relay)
                    && relay.target_process_id == process_id
                    && relay.verified_application_id.as_deref() == route.application_id.as_deref()
                    && relay.verified_application_id.is_some()
            });
            let matching_group_id = matching_verified_group.map(|relay| relay.capture_group_id.as_str());
            if let Some(group_id) = matching_group_id {
                if active_outputs.contains(&(group_id.to_owned(), endpoint_backend_object_id.to_owned()))
                    && relays.iter().any(|relay| {
                        is_active(relay)
                            && relay.capture_group_id == group_id
                            && relay.endpoint_id == endpoint_backend_object_id
                            && relay.saved_route_id.as_deref() != Some(saved_route.id.as_str())
                            && (relay.gain_millidb != saved_route.gain_millidb
                                || relay.muted != saved_route.muted
                                || relay.channel_map != saved_route.channel_map)
                    })
                {
                    decision.detail = "another saved route owns this shared endpoint with different gain/mute/channel-map controls".to_owned();
                    return decision;
                }
            }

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
                    && relay.verified_application_id.as_deref()
                        == route.application_id.as_deref()
                {
                    if relay.channel_map != saved_route.channel_map {
                        decision.action = AudioReconciliationAction::WouldStop;
                        decision.detail = "active relay channel map differs from saved intent; stop it before starting a replacement with the updated map".to_owned();
                    } else if relay.gain_millidb == saved_route.gain_millidb
                        && relay.muted == saved_route.muted
                    {
                        decision.action = AudioReconciliationAction::Unchanged;
                        decision.detail = "active relay matches the fresh target and saved route controls".to_owned();
                    } else {
                        decision.action = AudioReconciliationAction::WouldUpdateControls;
                        decision.detail = "active relay target matches, but its experimental output controls differ from saved intent".to_owned();
                    }
                } else {
                    decision.action = AudioReconciliationAction::WouldStop;
                    decision.detail =
                        "active associated relay targets a different process or endpoint; stop it before considering a replacement".to_owned();
                }
                return decision;
            }

            if relays.iter().any(|relay| {
                is_active(relay)
                    && relay.target_process_id == process_id
                    && (route.application_id.as_deref().is_none_or(|application_id| {
                        relay.verified_application_id.as_deref() != Some(application_id)
                    }) || relay.verified_application_id.is_none())
            }) {
                let conflict = relays.iter().find(|relay| {
                    is_active(relay)
                        && relay.target_process_id == process_id
                        && (route.application_id.as_deref().is_none_or(|application_id| {
                            relay.verified_application_id.as_deref() != Some(application_id)
                        }) || relay.verified_application_id.is_none())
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
            let same_output_exists = matching_group_id.is_some_and(|group_id| {
                active_outputs.contains(&(group_id.to_owned(), endpoint_backend_object_id.to_owned()))
            });
            let group_output_count = matching_group_id.map_or(0, |group_id| {
                active_outputs
                    .iter()
                    .filter(|(active_group_id, _)| active_group_id == group_id)
                    .count()
            });
            let group_limit_reached =
                matching_group_id.is_some() && group_output_count >= 4 && !same_output_exists;
            let new_group_limit_reached =
                matching_group_id.is_none() && active_group_ids.len() >= 4;
            if group_limit_reached
                || new_group_limit_reached
                || (!same_output_exists && active_outputs.len() >= max_active_relays)
            {
                decision.detail = format!(
                    "active process-group/output limit is reached ({max_active_relays}); active relay IDs: {}",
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
                capture_group_id: relay.capture_group_id.clone(),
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
                    "associated saved route no longer exists, but relay is already terminal"
                        .to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AudioDirection;
    use crate::preflight::AudioRoutePreflight;
    use crate::routing_store::{
        AudioIntentPlumb, AudioIntentPlumbKind, AudioIntentRoute, AudioMatchPreference,
    };

    const APP_ID: &str = "exe:c:\\apps\\player.exe";

    fn route_document() -> AudioIntentDocument {
        AudioIntentDocument {
            schema_version: 4,
            plumbs: vec![
                AudioIntentPlumb {
                    id: "app".to_owned(),
                    name: "Player".to_owned(),
                    kind: AudioIntentPlumbKind::Application,
                    direction: AudioDirection::Source,
                    matching: AudioMatchPreference {
                        application_id: Some(APP_ID.to_owned()),
                        ..AudioMatchPreference::default()
                    },
                },
                AudioIntentPlumb {
                    id: "speaker".to_owned(),
                    name: "Speaker".to_owned(),
                    kind: AudioIntentPlumbKind::PhysicalDevice,
                    direction: AudioDirection::Sink,
                    matching: AudioMatchPreference::default(),
                },
            ],
            routes: vec![AudioIntentRoute {
                id: "route-new".to_owned(),
                source_id: "app".to_owned(),
                destination_id: "speaker".to_owned(),
                enabled: true,
                experimental_auto_reconcile: true,
                gain_millidb: 0,
                muted: false,
                channel_map: None,
            }],
            ..AudioIntentDocument::default()
        }
    }

    fn eligible_preflight(endpoint: &str) -> AudioIntentPreflight {
        AudioIntentPreflight {
            routes: vec![AudioRoutePreflight {
                route_id: "route-new".to_owned(),
                source_plumb_id: "app".to_owned(),
                destination_plumb_id: "speaker".to_owned(),
                enabled: true,
                status: AudioRoutePreflightStatus::UnsupportedCapability,
                application_id: Some(APP_ID.to_owned()),
                endpoint_stable_id: Some("stable-speaker".to_owned()),
                application_candidates_observed: 1,
                endpoint_candidates_observed: 1,
                stream_id: Some("stream".to_owned()),
                stream_backend_object_id: Some("session".to_owned()),
                process_id: Some(4242),
                endpoint_id: Some("stable-speaker".to_owned()),
                endpoint_backend_object_id: Some(endpoint.to_owned()),
                inventory_truncated: false,
                experimental_relay_eligibility: ExperimentalRelayEligibility::Eligible,
                experimental_relay_detail: "eligible".to_owned(),
                detail: "route application unsupported".to_owned(),
            }],
        }
    }

    fn relay(
        route_id: &str,
        group_id: &str,
        endpoint: &str,
        application_id: Option<&str>,
    ) -> AudioRelayReconciliationObservation {
        AudioRelayReconciliationObservation {
            relay_id: format!("relay-{route_id}"),
            capture_group_id: group_id.to_owned(),
            saved_route_id: Some(route_id.to_owned()),
            origin: "automatic".to_owned(),
            target_process_id: 4242,
            endpoint_id: endpoint.to_owned(),
            verified_application_id: application_id.map(str::to_owned),
            gain_millidb: 0,
            muted: false,
            channel_map: None,
            status: "experimental_rendering_unverified".to_owned(),
        }
    }

    fn action(
        relays: &[AudioRelayReconciliationObservation],
        max_outputs: usize,
    ) -> AudioReconciliationAction {
        preview_audio_route_reconciliation(
            &route_document(),
            &eligible_preflight("backend-new"),
            relays,
            max_outputs,
        )
        .routes[0]
            .action
    }

    fn action_with_controls(
        relays: &[AudioRelayReconciliationObservation],
        gain_millidb: i32,
        muted: bool,
    ) -> AudioReconciliationAction {
        let mut document = route_document();
        document.routes[0].gain_millidb = gain_millidb;
        document.routes[0].muted = muted;
        preview_audio_route_reconciliation(
            &document,
            &eligible_preflight("backend-new"),
            relays,
            16,
        )
        .routes[0]
            .action
    }

    fn action_with_channel_map(
        relays: &[AudioRelayReconciliationObservation],
        channel_map: Option<Vec<u8>>,
    ) -> AudioReconciliationAction {
        let mut document = route_document();
        document.routes[0].channel_map = channel_map;
        preview_audio_route_reconciliation(
            &document,
            &eligible_preflight("backend-new"),
            relays,
            16,
        )
        .routes[0]
            .action
    }

    #[test]
    fn verified_group_can_add_a_distinct_endpoint() {
        assert_eq!(
            action(
                &[relay("route-old", "group-a", "backend-old", Some(APP_ID))],
                16
            ),
            AudioReconciliationAction::WouldStart
        );
    }

    #[test]
    fn existing_same_endpoint_does_not_consume_another_output_slot() {
        let relays = (0..4)
            .map(|index| {
                relay(
                    &format!("route-{index}"),
                    "group-a",
                    if index == 0 {
                        "backend-new"
                    } else {
                        "other-endpoint"
                    },
                    Some(APP_ID),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(action(&relays, 4), AudioReconciliationAction::WouldStart);
    }

    #[test]
    fn same_pid_with_different_or_unverified_application_is_blocked() {
        for application_id in [Some("exe:c:\\apps\\other.exe"), None] {
            assert_eq!(
                action(
                    &[relay(
                        "route-old",
                        "other-group",
                        "backend-old",
                        application_id
                    )],
                    16
                ),
                AudioReconciliationAction::Blocked
            );
        }
    }

    #[test]
    fn verified_group_and_global_output_capacity_are_enforced() {
        let four_group_outputs = (0..4)
            .map(|index| {
                relay(
                    &format!("route-{index}"),
                    "group-a",
                    &format!("backend-{index}"),
                    Some(APP_ID),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            action(&four_group_outputs, 16),
            AudioReconciliationAction::Blocked
        );

        let at_global_capacity = vec![relay("route-old", "group-a", "backend-old", Some(APP_ID))];
        assert_eq!(
            action(&at_global_capacity, 1),
            AudioReconciliationAction::Blocked
        );

        let four_groups = (0..4)
            .map(|index| {
                relay(
                    &format!("route-{index}"),
                    &format!("group-{index}"),
                    &format!("backend-{index}"),
                    Some(&format!("exe:c:\\apps\\other-{index}.exe")),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(action(&four_groups, 16), AudioReconciliationAction::Blocked);
    }

    #[test]
    fn preview_reports_stale_controls_and_blocks_shared_endpoint_conflicts() {
        let mut stale = relay("route-new", "group-a", "backend-new", Some(APP_ID));
        stale.gain_millidb = 0;
        assert_eq!(
            action_with_controls(&[stale], 1_000, false),
            AudioReconciliationAction::WouldUpdateControls
        );

        let mut conflicting = relay("route-old", "group-a", "backend-new", Some(APP_ID));
        conflicting.gain_millidb = 0;
        assert_eq!(
            action_with_controls(&[conflicting], 1_000, false),
            AudioReconciliationAction::Blocked
        );

        let active_default_map = relay("route-new", "group-a", "backend-new", Some(APP_ID));
        assert_eq!(
            action_with_channel_map(&[active_default_map], Some(vec![1, 0])),
            AudioReconciliationAction::WouldStop
        );

        let mut conflicting_map = relay("route-old", "group-a", "backend-new", Some(APP_ID));
        conflicting_map.channel_map = Some(vec![1, 0]);
        assert_eq!(
            action(&[conflicting_map], 16),
            AudioReconciliationAction::Blocked
        );
    }
}
