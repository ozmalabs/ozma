// SPDX-License-Identifier: AGPL-3.0-only
//! Read-only preflight for durable audio route intent.
//!
//! This planner resolves only exact stable Plumb selectors against a supplied
//! [`AudioGraph`]. It performs no backend I/O, changes no audio state, and
//! never starts the Windows experimental process relay.

use serde::{Deserialize, Serialize};

use crate::model::{AudioDirection, AudioEndpoint, AudioGraph, AudioStream};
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
    /// Human-readable reason for the status.
    pub detail: String,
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
/// Application matchers are compared only by exact `application_id` against
/// render-side streams (`AudioDirection::Source`). Device matchers are
/// compared only by exact stable ID against sink endpoints. No friendly-name,
/// executable-path, PID, or runtime-session guessing is performed. When the
/// graph is truncated, absence and uniqueness cannot be established, so no
/// transient stream or endpoint references are returned.
pub fn preflight_audio_routes(
    document: &AudioIntentDocument,
    graph: &AudioGraph,
) -> AudioIntentPreflight {
    AudioIntentPreflight {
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
    }
}

fn preflight_route(
    route: &crate::routing_store::AudioIntentRoute,
    source: Option<&AudioIntentPlumb>,
    destination: Option<&AudioIntentPlumb>,
    graph: &AudioGraph,
) -> AudioRoutePreflight {
    let application_id = source.and_then(|plumb| {
        plumb
            .matching
            .application_id
            .as_ref()
            .filter(|value| !value.is_empty())
            .cloned()
    });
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
    if !application_id.is_some() {
        result.status = AudioRoutePreflightStatus::ApplicationMatcherUnsupported;
        result.detail = if source.matching.executable_path.is_some() {
            "graph streams expose no executable-path selector; an exact application_id matcher is required".to_owned()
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
                && application_id.as_deref() == Some(stream.application_id.as_str())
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
