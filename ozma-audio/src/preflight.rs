// SPDX-License-Identifier: AGPL-3.0-only
//! Read-only preflight for durable audio route intent.
//!
//! This planner resolves only exact stable Plumb selectors against a supplied
//! [`AudioGraph`]. It performs no backend I/O, changes no audio state, and
//! never starts the Windows experimental process relay.

use serde::{Deserialize, Serialize};

use crate::model::{
    is_valid_package_application_user_model_id, AudioDirection, AudioEndpoint, AudioGraph,
    AudioRuntimeStatus, AudioStream,
};
use crate::routing_store::{AudioIntentDocument, AudioIntentPlumb, AudioIntentPlumbKind};

/// Non-mutating assessment of all routes in one durable intent document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioIntentPreflight {
    pub routes: Vec<AudioRoutePreflight>,
}

/// Resolution and capability state for one saved route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRoutePreflight {
    /// Durable route ID from the saved intent document.
    pub route_id: String,
    /// Durable Plumb IDs; these are retained even when runtime resolution fails.
    pub source_plumb_id: String,
    pub destination_plumb_id: String,
    pub enabled: bool,
    pub status: AudioRoutePreflightStatus,
    /// Stable application selector used by the source Plumb, if supported.
    pub application_id: Option<String>,
    /// Stable device selector used by the destination Plumb, if present.
    pub endpoint_stable_id: Option<String>,
    /// Number of render streams matching the stable application selector.
    /// This is a lower bound when `inventory_truncated` is true.
    pub application_candidates_observed: usize,
    /// Number of endpoints matching the stable device selector.
    /// This is a lower bound when `inventory_truncated` is true.
    pub endpoint_candidates_observed: usize,
    /// Stable graph stream ID, only set for one unambiguous matching stream.
    pub stream_id: Option<String>,
    /// Transient backend session ID, only set for one unambiguous match.
    pub stream_backend_object_id: Option<String>,
    /// Transient process ID, only set for one unambiguous matching stream.
    pub process_id: Option<u32>,
    /// Stable graph endpoint ID, only set for one unambiguous matching endpoint.
    pub endpoint_id: Option<String>,
    /// Transient backend endpoint handle, only set for one unambiguous match.
    pub endpoint_backend_object_id: Option<String>,
    /// True if the supplied graph reports that any inventory was bounded.
    pub inventory_truncated: bool,
    /// Whether this exact saved target can be used for the separate
    /// experimental Windows process relay. This does not mean the route API
    /// can apply the saved route.
    #[serde(default)]
    pub experimental_relay_eligibility: ExperimentalRelayEligibility,
    /// Why the route is or is not eligible for a manual experimental relay.
    #[serde(default)]
    pub experimental_relay_detail: String,
    /// Human-readable reason for the status.
    pub detail: String,
}

/// Separate capability result for the manual process-loopback relay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentalRelayEligibility {
    /// This node has no relay implementation available.
    #[default]
    Unavailable,
    /// The current route or inventory cannot safely resolve a relay target.
    Ineligible,
    /// A manual experimental relay can be attempted for the resolved target.
    Eligible,
}

/// Preflight states for a persisted route. These do not claim runtime
/// realization; `ReadyButUnapplied` is still only a read-only assessment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRoutePreflightStatus {
    Disabled,
    InvalidIntent,
    ApplicationMatcherUnsupported,
    ApplicationMissing,
    ApplicationAmbiguous,
    EndpointMissing,
    EndpointAmbiguous,
    EndpointInactive,
    InventoryIncomplete,
    UnsupportedCapability,
    ReadyButUnapplied,
}

/// Resolve every saved route against the supplied graph without applying it.
///
/// Application matchers are compared by exact `application_id` against the
/// stream's durable application identity or optional exact Windows package
/// AUMID. On the Windows WASAPI graph only, a full executable path can supply
/// the same `exe:<lowercase path>` selector emitted by the Windows inventory
/// when `application_id` is absent. Device matchers are compared only by exact
/// stable ID against sink endpoints. No friendly-name, PID, or runtime-session guessing is
/// performed. When the graph is truncated, absence and uniqueness cannot be
/// established, so no transient stream or endpoint references are returned.
pub fn preflight_audio_routes(
    document: &AudioIntentDocument,
    graph: &AudioGraph,
) -> AudioIntentPreflight {
    preflight_audio_routes_with_experimental_relay(document, graph, false)
}

/// Resolve saved routes and independently assess eligibility for the
/// experimental process-loopback relay when that node feature is available.
/// The normal route `status` remains unchanged, including
/// `UnsupportedCapability` when generic route application is unavailable.
pub fn preflight_audio_routes_with_experimental_relay(
    document: &AudioIntentDocument,
    graph: &AudioGraph,
    relay_available: bool,
) -> AudioIntentPreflight {
    let relay_available = relay_available
        && graph
            .backends
            .iter()
            .any(|backend| backend.id == "windows.wasapi");
    let mut preflight = AudioIntentPreflight {
        routes: document
            .routes
            .iter()
            .map(|route| {
                let source = document
                    .plumbs
                    .iter()
                    .find(|plumb| plumb.id == route.source_id);
                let destination = document
                    .plumbs
                    .iter()
                    .find(|plumb| plumb.id == route.destination_id);
                preflight_route(route, source, destination, graph)
            })
            .collect(),
    };
    for route in &mut preflight.routes {
        if !relay_available {
            route.experimental_relay_eligibility = ExperimentalRelayEligibility::Unavailable;
            route.experimental_relay_detail =
                "the Windows experimental process relay is unavailable on this node".to_owned();
            continue;
        }
        let source_is_active = route.stream_id.as_deref().is_some_and(|stream_id| {
            graph.streams.iter().any(|stream| {
                stream.id == stream_id && stream.runtime.status == AudioRuntimeStatus::Active
            })
        });
        let endpoint_is_active_sink = route.endpoint_id.as_deref().is_some_and(|endpoint_id| {
            graph.endpoints.iter().any(|endpoint| {
                endpoint.id == endpoint_id
                    && endpoint.direction == AudioDirection::Sink
                    && endpoint.active
            })
        });
        let intent_shape_is_relayable = {
            let source = document
                .plumbs
                .iter()
                .find(|plumb| plumb.id == route.source_plumb_id);
            let destination = document
                .plumbs
                .iter()
                .find(|plumb| plumb.id == route.destination_plumb_id);
            source.is_some_and(|source| {
                source.kind == AudioIntentPlumbKind::Application
                    && source.direction == AudioDirection::Source
                    && source.matching.application_id.as_deref() == route.application_id.as_deref()
                    && route.application_id.is_some()
            }) && destination.is_some_and(|destination| {
                matches!(
                    destination.kind,
                    AudioIntentPlumbKind::PhysicalDevice | AudioIntentPlumbKind::VirtualDevice
                ) && destination.direction == AudioDirection::Sink
                    && destination
                        .matching
                        .device
                        .as_ref()
                        .and_then(|device| device.stable_id.as_deref())
                        == route.endpoint_stable_id.as_deref()
                    && route.endpoint_stable_id.is_some()
            })
        };
        let application_identity_is_verifiable = route
            .application_id
            .as_deref()
            .is_some_and(is_supported_windows_application_identity);
        let route_status_relayable = matches!(
            route.status,
            AudioRoutePreflightStatus::ReadyButUnapplied
                | AudioRoutePreflightStatus::UnsupportedCapability
        );
        let unique_active_target = route.application_candidates_observed == 1
            && route.endpoint_candidates_observed == 1
            && source_is_active
            && endpoint_is_active_sink
            && intent_shape_is_relayable
            && application_identity_is_verifiable
            && route.process_id.is_some_and(|pid| pid != 0)
            && route
                .endpoint_id
                .as_ref()
                .is_some_and(|id| !id.trim().is_empty())
            && route
                .endpoint_backend_object_id
                .as_ref()
                .is_some_and(|id| !id.trim().is_empty())
            && !route.inventory_truncated
            && route_status_relayable;
        if unique_active_target {
            route.experimental_relay_eligibility = ExperimentalRelayEligibility::Eligible;
            route.experimental_relay_detail = "an exact application and active endpoint resolve uniquely in a complete inventory; this only permits a manual experimental relay and does not apply the saved route".to_owned();
        } else {
            route.experimental_relay_eligibility = ExperimentalRelayEligibility::Ineligible;
            route.experimental_relay_detail = if route.inventory_truncated {
                "the graph is truncated, so relay target uniqueness cannot be established"
                    .to_owned()
            } else if route.process_id.is_none_or(|pid| pid == 0) {
                "the unique matching render stream has no valid transient process ID".to_owned()
            } else if !source_is_active {
                "the unique matching render stream is not currently active".to_owned()
            } else if !endpoint_is_active_sink {
                "the unique matching output endpoint is not an active render endpoint".to_owned()
            } else if !intent_shape_is_relayable {
                "the route does not use a supported application-source to render-endpoint intent shape".to_owned()
            } else if !application_identity_is_verifiable {
                "the application identity is neither an exe:<full Windows image path> nor a valid package AUMID that can be verified on the process handle".to_owned()
            } else if !route_status_relayable {
                format!(
                    "route preflight is not eligible for experimental relay: {}",
                    route.detail
                )
            } else if route
                .endpoint_id
                .as_ref()
                .is_none_or(|id| id.trim().is_empty())
                || route
                    .endpoint_backend_object_id
                    .as_ref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                "the unique matching output endpoint has no live backend ID".to_owned()
            } else {
                format!(
                    "route preflight is not eligible for experimental relay: {}",
                    route.detail
                )
            };
        }
    }
    preflight
}

fn is_full_windows_image_path(path: &str) -> bool {
    let path = path.trim();
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/'))
        || path.starts_with("\\\\")
        || path.starts_with("//")
}

fn preflight_route(
    route: &crate::routing_store::AudioIntentRoute,
    source: Option<&AudioIntentPlumb>,
    destination: Option<&AudioIntentPlumb>,
    graph: &AudioGraph,
) -> AudioRoutePreflight {
    let application_id = source.and_then(|plumb| resolve_application_id(plumb, graph));
    let endpoint_stable_id = destination.and_then(|plumb| {
        plumb
            .matching
            .device
            .as_ref()
            .and_then(|device| device.stable_id.clone())
            .filter(|value| !value.is_empty())
    });
    let mut result = AudioRoutePreflight {
        route_id: route.id.clone(),
        source_plumb_id: route.source_id.clone(),
        destination_plumb_id: route.destination_id.clone(),
        enabled: route.enabled,
        status: AudioRoutePreflightStatus::InvalidIntent,
        application_id: application_id.clone(),
        endpoint_stable_id: endpoint_stable_id.clone(),
        application_candidates_observed: 0,
        endpoint_candidates_observed: 0,
        stream_id: None,
        stream_backend_object_id: None,
        process_id: None,
        endpoint_id: None,
        endpoint_backend_object_id: None,
        inventory_truncated: graph.truncated,
        experimental_relay_eligibility: ExperimentalRelayEligibility::Unavailable,
        experimental_relay_detail: String::new(),
        detail: String::new(),
    };

    if !route.enabled {
        result.status = AudioRoutePreflightStatus::Disabled;
        result.detail = "saved route is disabled".to_owned();
        return result;
    }

    let Some(source) = source else {
        result.detail = "source Plumb does not exist in the intent document".to_owned();
        return result;
    };
    let Some(destination) = destination else {
        result.detail = "destination Plumb does not exist in the intent document".to_owned();
        return result;
    };
    if source.kind != AudioIntentPlumbKind::Application
        || source.direction != AudioDirection::Source
    {
        result.status = AudioRoutePreflightStatus::UnsupportedCapability;
        result.detail = "source Plumb must be an application render/source Plumb".to_owned();
        return result;
    }
    if application_id.is_none() {
        result.status = AudioRoutePreflightStatus::ApplicationMatcherUnsupported;
        result.detail = if source.matching.executable_path.is_some() {
            "executable_path can only be resolved on a Windows WASAPI graph when it is a full Windows image path; otherwise an exact application_id matcher is required".to_owned()
        } else {
            "source Plumb has no application_id matcher".to_owned()
        };
        return result;
    }

    let matching_streams = graph
        .streams
        .iter()
        .filter(|stream| {
            stream.direction == AudioDirection::Source
                && application_id
                    .as_deref()
                    .is_some_and(|identity| stream.matches_application_identity(identity))
        })
        .collect::<Vec<_>>();
    result.application_candidates_observed = matching_streams.len();

    if destination.kind != AudioIntentPlumbKind::PhysicalDevice
        && destination.kind != AudioIntentPlumbKind::VirtualDevice
    {
        result.status = AudioRoutePreflightStatus::UnsupportedCapability;
        result.detail = "destination Plumb is not a physical or virtual render endpoint".to_owned();
        return result;
    }
    if destination.direction != AudioDirection::Sink {
        result.status = AudioRoutePreflightStatus::UnsupportedCapability;
        result.detail = "destination Plumb must be a render/sink endpoint".to_owned();
        return result;
    }
    let Some(endpoint_stable_id) = endpoint_stable_id.as_deref() else {
        result.status = AudioRoutePreflightStatus::EndpointMissing;
        result.detail = "destination Plumb has no stable device ID matcher".to_owned();
        return result;
    };
    let matching_endpoints = graph
        .endpoints
        .iter()
        .filter(|endpoint| endpoint.id == endpoint_stable_id)
        .collect::<Vec<_>>();
    result.endpoint_candidates_observed = matching_endpoints.len();

    if matching_streams.len() > 1 {
        result.status = AudioRoutePreflightStatus::ApplicationAmbiguous;
        result.detail = format!(
            "application_id matched {} render streams; no session or PID was selected",
            matching_streams.len()
        );
        return result;
    }
    if matching_streams.len() != 1 {
        result.status = if graph.truncated {
            AudioRoutePreflightStatus::InventoryIncomplete
        } else {
            AudioRoutePreflightStatus::ApplicationMissing
        };
        result.detail = if graph.truncated {
            "no matching render stream was observed, but the graph is truncated".to_owned()
        } else {
            "no render stream matches the stable application_id".to_owned()
        };
        return result;
    }
    if matching_endpoints.len() > 1 {
        result.status = AudioRoutePreflightStatus::EndpointAmbiguous;
        result.detail = format!(
            "stable device ID matched {} endpoints; no endpoint was selected",
            matching_endpoints.len()
        );
        return result;
    }
    if matching_endpoints.is_empty() {
        result.status = if graph.truncated {
            AudioRoutePreflightStatus::InventoryIncomplete
        } else {
            AudioRoutePreflightStatus::EndpointMissing
        };
        result.detail = if graph.truncated {
            "no matching endpoint was observed, but the graph is truncated".to_owned()
        } else {
            "no endpoint matches the stable device ID".to_owned()
        };
        return result;
    }
    if graph.truncated {
        result.status = AudioRoutePreflightStatus::InventoryIncomplete;
        result.detail =
            "graph inventory is truncated, so app/endpoint uniqueness cannot be established"
                .to_owned();
        return result;
    }

    let stream = matching_streams[0];
    let endpoint = matching_endpoints[0];
    // Only expose either side's runtime references when both sides resolved
    // uniquely in a complete inventory.
    attach_stream_reference(&mut result, stream);
    attach_endpoint_reference(&mut result, endpoint);
    if endpoint.direction != AudioDirection::Sink {
        result.status = AudioRoutePreflightStatus::UnsupportedCapability;
        result.detail = "matched endpoint is not a render/sink endpoint".to_owned();
        return result;
    }
    if !endpoint.active {
        result.status = AudioRoutePreflightStatus::EndpointInactive;
        result.detail = "matched render endpoint is currently inactive".to_owned();
        return result;
    }
    if let Some(reason) = routing_unsupported_reason(graph, stream, endpoint) {
        result.status = AudioRoutePreflightStatus::UnsupportedCapability;
        result.detail = reason;
        return result;
    }

    result.status = AudioRoutePreflightStatus::ReadyButUnapplied;
    result.detail = "stable app and endpoint selectors resolve and advertise routing support; this planner does not apply the route".to_owned();
    result
}

fn resolve_application_id(source: &AudioIntentPlumb, graph: &AudioGraph) -> Option<String> {
    if let Some(application_id) = source
        .matching
        .application_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        return Some(application_id.to_owned());
    }

    let has_windows_wasapi_graph = graph
        .backends
        .iter()
        .any(|backend| backend.id == "windows.wasapi");
    if !has_windows_wasapi_graph {
        return None;
    }
    let executable_path = source.matching.executable_path.as_deref()?.trim();
    is_full_windows_image_path(executable_path)
        .then(|| format!("exe:{}", executable_path.to_lowercase()))
}

fn is_supported_windows_application_identity(identity: &str) -> bool {
    identity
        .strip_prefix("exe:")
        .is_some_and(is_full_windows_image_path)
        || is_valid_package_application_user_model_id(identity)
}

fn attach_stream_reference(result: &mut AudioRoutePreflight, stream: &AudioStream) {
    result.stream_id = Some(stream.id.clone());
    result.stream_backend_object_id = stream.runtime.backend_object_id.clone();
    result.process_id = stream.process_id;
}

fn attach_endpoint_reference(result: &mut AudioRoutePreflight, endpoint: &AudioEndpoint) {
    result.endpoint_id = Some(endpoint.id.clone());
    result.endpoint_backend_object_id = endpoint.runtime.backend_object_id.clone();
}

fn routing_unsupported_reason(
    graph: &AudioGraph,
    stream: &AudioStream,
    endpoint: &AudioEndpoint,
) -> Option<String> {
    if !stream.capabilities.routing {
        return Some("app stream does not advertise routing capability".to_owned());
    }
    if !endpoint.capabilities.routing {
        return Some("output endpoint does not advertise routing capability".to_owned());
    }
    for backend_id in [
        stream.runtime.backend.as_deref(),
        endpoint.runtime.backend.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if graph
            .backends
            .iter()
            .find(|backend| backend.id == backend_id)
            .is_some_and(|backend| !backend.capabilities.routing)
        {
            return Some(format!(
                "backend {backend_id} does not advertise routing capability"
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AudioBackendState, AudioCapabilities, AudioEndpointKind, AudioRuntime, AudioStream,
    };
    use crate::routing_store::{AudioDeviceMatch, AudioIntentRoute, AudioMatchPreference};

    fn source(application_id: Option<&str>, executable_path: Option<&str>) -> AudioIntentPlumb {
        AudioIntentPlumb {
            id: "app".to_owned(),
            name: "App".to_owned(),
            kind: AudioIntentPlumbKind::Application,
            direction: AudioDirection::Source,
            matching: AudioMatchPreference {
                application_id: application_id.map(str::to_owned),
                executable_path: executable_path.map(str::to_owned),
                ..AudioMatchPreference::default()
            },
        }
    }

    fn graph(backend_ids: &[&str]) -> AudioGraph {
        AudioGraph {
            backends: backend_ids
                .iter()
                .map(|id| AudioBackendState {
                    id: (*id).to_owned(),
                    name: (*id).to_owned(),
                    runtime: AudioRuntime::default(),
                    capabilities: AudioCapabilities::default(),
                })
                .collect(),
            ..AudioGraph::default()
        }
    }

    fn packaged_route_preflight(selector: &str, stream_aumid: Option<&str>) -> AudioRoutePreflight {
        let source = source(Some(selector), None);
        let destination = AudioIntentPlumb {
            id: "speaker".into(),
            name: "Speaker".into(),
            kind: AudioIntentPlumbKind::PhysicalDevice,
            direction: AudioDirection::Sink,
            matching: AudioMatchPreference {
                device: Some(AudioDeviceMatch {
                    stable_id: Some("endpoint-stable".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let route = AudioIntentRoute {
            id: "route".into(),
            source_id: source.id.clone(),
            destination_id: destination.id.clone(),
            enabled: true,
            experimental_auto_reconcile: false,
            gain_millidb: 0,
            muted: false,
            channel_map: None,
        };
        let stream = AudioStream {
            id: "stream:1".into(),
            application_id: "exe:c:\\apps\\player.exe".into(),
            application_user_model_id: stream_aumid.map(str::to_owned),
            process_id: Some(42),
            name: "Player".into(),
            direction: AudioDirection::Source,
            endpoint_id: None,
            capabilities: AudioCapabilities::default(),
            runtime: AudioRuntime {
                status: AudioRuntimeStatus::Active,
                backend: Some("windows.wasapi".into()),
                backend_object_id: Some("stream-runtime".into()),
                detail: None,
            },
        };
        let endpoint = AudioEndpoint {
            id: "endpoint-stable".into(),
            name: "Speaker".into(),
            kind: AudioEndpointKind::Physical,
            direction: AudioDirection::Sink,
            active: true,
            default_roles: Vec::new(),
            native_channel_configuration: None,
            shared_mode_mix_format: None,
            meter: None,
            capabilities: AudioCapabilities::default(),
            runtime: AudioRuntime {
                status: AudioRuntimeStatus::Active,
                backend: Some("windows.wasapi".into()),
                backend_object_id: Some("endpoint-runtime".into()),
                detail: None,
            },
        };
        let graph = AudioGraph {
            streams: vec![stream],
            endpoints: vec![endpoint],
            ..AudioGraph::default()
        };
        preflight_route(&route, Some(&source), Some(&destination), &graph)
    }

    #[test]
    fn route_preflight_matches_packaged_application_identity_exactly() {
        let result =
            packaged_route_preflight("Vendor.Player_123!Player", Some("Vendor.Player_123!Player"));
        assert_eq!(result.application_candidates_observed, 1);
        assert_eq!(result.stream_id.as_deref(), Some("stream:1"));
        assert_eq!(result.process_id, Some(42));
    }

    #[test]
    fn route_preflight_does_not_guess_packaged_identity_from_partial_case_or_pid() {
        for selector in [
            "Vendor.Player_123!Play",
            "vendor.player_123!Player",
            "Another.Package_123!Player",
        ] {
            let result = packaged_route_preflight(selector, Some("Vendor.Player_123!Player"));
            assert_eq!(result.application_candidates_observed, 0, "{selector}");
            assert_eq!(result.stream_id, None, "{selector}");
            assert_eq!(result.process_id, None, "{selector}");
        }

        let inaccessible = packaged_route_preflight("Vendor.Player_123!Player", None);
        assert_eq!(inaccessible.application_candidates_observed, 0);
        assert_eq!(inaccessible.process_id, None);
    }

    #[test]
    fn windows_preflight_derives_app_selector_from_full_executable_path() {
        let app = source(None, Some(r"C:\Program Files\Player\PLAYER.EXE"));
        let graph = graph(&["windows.wasapi"]);

        assert_eq!(
            resolve_application_id(&app, &graph).as_deref(),
            Some(r"exe:c:\program files\player\player.exe")
        );
    }

    #[test]
    fn explicit_application_id_takes_precedence_over_executable_path() {
        let app = source(
            Some("vendor.player"),
            Some(r"C:\Program Files\Player\player.exe"),
        );
        let graph = graph(&["windows.wasapi"]);

        assert_eq!(
            resolve_application_id(&app, &graph).as_deref(),
            Some("vendor.player")
        );
    }

    #[test]
    fn executable_path_is_not_projected_into_non_windows_identity() {
        let app = source(None, Some(r"C:\Program Files\Player\player.exe"));
        let graph = graph(&["pipewire"]);

        assert_eq!(resolve_application_id(&app, &graph), None);
    }

    #[test]
    fn invalid_windows_path_does_not_become_an_application_selector() {
        let app = source(None, Some("player.exe"));
        let graph = graph(&["windows.wasapi"]);

        assert_eq!(resolve_application_id(&app, &graph), None);
    }
}
