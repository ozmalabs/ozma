// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Offline read-only shadow qualification against the real `ozma-capability`
//! Rust host and ABI 1.6 negotiation, with a test-only worker projecting from
//! an independent sanitized snapshot.
//!
//! No production wiring, worker registration, live process, provider, network
//! or credentials are involved. The Python controller is exercised only
//! locally with a temporary SQLite index and synthetic fixture data.

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::Fault;
use ozma_capability::host::{
    Authenticated, CallBody, Host, HostConfig, HttpCall, HttpOutcome, NoCoreService, ReplyBody,
    RouteLookup,
};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_media_parity::fixture::{harness_path, parse_json_file};
use ozma_media_parity::shadow::{
    assert_projected_matches_observed, project_continue_watching, project_playback,
    project_progress, validate_snapshot, ShadowAuthDescriptor, ShadowCallAuth,
    ShadowObservationsFixture, ShadowObservedResponse, ShadowOfferGrant, ShadowProjectedResponse,
    ShadowProviderUserData, ShadowRequest, ShadowScenario, ShadowSnapshot,
    SHADOW_OBSERVATIONS_SCHEMA,
};
use ozma_media_parity::wire::strict_parse;
use serde::Deserialize;
use serde_json::{json, Value};

const CAPABILITY_ID: &str = "media-shadow-fixture";
const SIGNING_SEED: [u8; 32] = [0x5a; 32];
const SIGNING_KEY_ID: &str = "shadow-fixture-key";
const NEGATIVE_SCHEMA: &str = "org.ozma.media.shadow-read-negative-fixtures/1";

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

fn manifest_json(contract_minor: u32) -> Value {
    json!({
        "id": CAPABILITY_ID,
        "version": "0.1.0",
        "contract": {"major": 1, "minor": contract_minor},
        "implementation": "rust-inproc",
        "origin": {"kind": "in-tree"},
        "entrypoint": CAPABILITY_ID,
        "provides": [],
        "requires": [],
        "routes": [
            {
                "id": "media.shadow.continue-watching",
                "path": "/api/v1/media/continue-watching",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            },
            {
                "id": "media.shadow.playback",
                "path": "/api/v1/media/playback",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            },
            {
                "id": "media.shadow.progress",
                "path": "/api/v1/media/progress",
                "methods": ["GET"],
                "auth": "required",
                "scope": "read",
                "kind": "http"
            }
        ],
        "events": {"publish": [], "subscribe": []},
        "resources": [],
        "dispatch": {
            "template": {"id": format!("controller.{CAPABILITY_ID}"), "revision": "1"},
            "instance_key": "singleton"
        },
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

fn signed_manifest(contract_minor: u32) -> (ManifestDocument, Vec<u8>) {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest_json(contract_minor),
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", SIGNING_KEY_ID, &SIGNING_SEED).unwrap();
    (
        ManifestDocument::from_value(doc.to_value()).unwrap(),
        public_key,
    )
}

struct ShadowReadWorker {
    snapshot: ShadowSnapshot,
    handler_calls: AtomicUsize,
    mutation_attempts: AtomicUsize,
}

impl ShadowReadWorker {
    fn new(snapshot: ShadowSnapshot) -> Self {
        Self {
            snapshot,
            handler_calls: AtomicUsize::new(0),
            mutation_attempts: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.handler_calls.load(Ordering::SeqCst)
    }

    fn mutations(&self) -> usize {
        self.mutation_attempts.load(Ordering::SeqCst)
    }
}

fn projected_response(response: ShadowProjectedResponse) -> HttpResponse {
    let mut http = HttpResponse::json(response.status, &response.body);
    if let Some(cache_control) = response.cache_control {
        http = http.header("cache-control", &cache_control);
    }
    http
}

fn auth_from_context(context: &ozma_capability::context::HttpContext) -> ShadowCallAuth {
    ShadowCallAuth {
        authenticated: context.principal.is_some(),
        principal_kind: context.principal.as_ref().map(|principal| {
            match principal.kind {
                PrincipalKind::User => "user",
                PrincipalKind::Node => "node",
                PrincipalKind::Service => "service",
            }
            .to_string()
        }),
        principal_id: context
            .principal
            .as_ref()
            .map(|principal| principal.id.as_wire().to_string()),
        auth_method: context
            .auth_method
            .map(|method| method.as_str().to_string()),
        scopes: context
            .scopes
            .as_ref()
            .map(|scopes| {
                scopes
                    .iter()
                    .map(|scope| scope.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

#[async_trait]
impl Capability for ShadowReadWorker {
    async fn http(&self, request: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        if request.method != Method::Get {
            self.mutation_attempts.fetch_add(1, Ordering::SeqCst);
            return Ok(HttpResponse::json(
                405,
                &json!({"detail": "Shadow qualification worker is read-only"}),
            ));
        }
        let auth = auth_from_context(&request.context);
        let projected = match request.route.as_str() {
            "media.shadow.continue-watching" => {
                self.handler_calls.fetch_add(1, Ordering::SeqCst);
                project_continue_watching(&self.snapshot, &auth)
            }
            "media.shadow.playback" => {
                self.handler_calls.fetch_add(1, Ordering::SeqCst);
                project_playback(&self.snapshot, &auth, &request.query)
            }
            "media.shadow.progress" => {
                self.handler_calls.fetch_add(1, Ordering::SeqCst);
                project_progress(&self.snapshot, &auth, &request.query)
            }
            _ => {
                self.mutation_attempts.fetch_add(1, Ordering::SeqCst);
                return Ok(HttpResponse::json(
                    404,
                    &json!({"detail": "Unknown shadow route"}),
                ));
            }
        };
        Ok(projected_response(projected))
    }
}

async fn host_with_worker(
    snapshot: ShadowSnapshot,
    contract_minor: u32,
) -> (Host, Arc<ShadowReadWorker>, u64) {
    let (doc, public_key) = signed_manifest(contract_minor);
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".to_string(),
        key_id: SIGNING_KEY_ID.to_string(),
        public_key,
    }])
    .unwrap();
    let host = Host::new(
        HostConfig::new(core_at(contract_minor)),
        verifier,
        Arc::new(NoCoreService),
    );
    let ticket = host.admit(&doc).expect("shadow manifest admitted");
    let worker = Arc::new(ShadowReadWorker::new(snapshot));
    host.attach_in_process(&ticket, worker.clone());
    host.activate(&ticket)
        .await
        .expect("shadow worker activates");
    assert_eq!(
        host.negotiated_minor(CAPABILITY_ID, ticket.generation),
        Some(contract_minor),
        "in-process host/worker negotiation"
    );
    (host, worker, ticket.generation)
}

fn authenticated(auth: &ozma_media_parity::shadow::ShadowAuthDescriptor) -> Authenticated {
    let kind = match auth.principal_kind.as_str() {
        "user" => PrincipalKind::User,
        "node" => PrincipalKind::Node,
        other => panic!("unsupported fixture principal kind {other}"),
    };
    let scopes = auth
        .scopes
        .iter()
        .map(|scope| match scope.as_str() {
            "read" => Scope::Read,
            "write" => Scope::Write,
            "admin" => Scope::Admin,
            other => panic!("unsupported fixture scope {other}"),
        })
        .collect();
    let method = match auth.auth_method.as_str() {
        "jwt" => AuthMethod::Jwt,
        "none" => AuthMethod::None,
        other => panic!("unsupported fixture auth method {other}"),
    };
    Authenticated {
        principal: Principal {
            kind,
            id: PrincipalId::new(auth.principal_id.clone()).unwrap(),
        },
        scopes,
        session: None,
        auth_method: Some(method),
    }
}

async fn call_host_with_request(host: &Host, request: &ShadowRequest) -> ShadowProjectedResponse {
    let method = Method::parse(&request.method)
        .unwrap_or_else(|| panic!("fixture method is invalid: {}", request.method));
    let call = HttpCall {
        method,
        path: request.path.clone(),
        query: request.query.clone(),
        headers: Vec::new(),
        body: CallBody::Empty,
        content_length: None,
        auth: request.auth.as_ref().map(authenticated),
        request_id: None,
        upgrade: false,
        client_cert: None,
    };
    outcome_to_projected(host.http(call).await)
}

fn outcome_to_projected(outcome: HttpOutcome) -> ShadowProjectedResponse {
    match outcome {
        HttpOutcome::Response {
            status,
            headers,
            body,
        } => {
            let bytes = match body {
                ReplyBody::Bytes(bytes) => bytes,
                other => panic!("unexpected streamed shadow answer: {other:?}"),
            };
            let body: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("shadow response is not JSON: {error}"));
            let cache_control = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("cache-control"))
                .map(|(_, value)| value.clone());
            ShadowProjectedResponse {
                status,
                cache_control,
                body,
            }
        }
        HttpOutcome::Unauthenticated => ShadowProjectedResponse::unauthenticated(),
        HttpOutcome::Fault(Fault::Denied) => ShadowProjectedResponse::insufficient_scope(),
        HttpOutcome::NotFound => ShadowProjectedResponse {
            status: 404,
            cache_control: None,
            body: json!({"detail": "Not Found"}),
        },
        HttpOutcome::MethodNotAllowed => ShadowProjectedResponse {
            status: 405,
            cache_control: None,
            body: json!({"detail": "Method Not Allowed"}),
        },
        other => panic!("unexpected host outcome for shadow request: {other:?}"),
    }
}

fn assert_valid_fixture_envelope(fixture: &ShadowObservationsFixture) {
    // Recorded source hashes are provenance shape only; never compare them to
    // current controller files, so unrelated api.py line changes cannot fail
    // the checked-in behavioral comparison.
    assert_eq!(fixture.schema, SHADOW_OBSERVATIONS_SCHEMA);
    assert_eq!(
        fixture.provenance.generator,
        "scripts/shadow_controller_capture.py"
    );
    assert!(fixture.purpose.contains("continue-watching"));
    assert!(fixture.purpose.contains("independent"));
    for relative in [
        "controller/api.py",
        "controller/media_index.py",
        "controller/media_playback.py",
        "controller/delivery_offers.py",
        "controller/media_catalog_runtime.py",
    ] {
        let digest = fixture
            .provenance
            .source_sha256
            .get(relative)
            .unwrap_or_else(|| panic!("missing source hash {relative}"));
        assert_eq!(digest.len(), 64, "{relative}");
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()), "{relative}");
    }
    let serialized = serde_json::to_string(fixture).unwrap();
    for forbidden in ["lease_token", "Bearer ", "token_digest", "jwt-key"] {
        assert!(
            !serialized.contains(forbidden),
            "fixture leaked forbidden marker {forbidden}"
        );
    }
}

async fn assert_fixture_matches_host(fixture: &ShadowObservationsFixture) -> usize {
    let mut dispatched = 0;
    for scenario in &fixture.scenarios {
        assert_valid_scenario(scenario);
        let (host, worker, generation) = host_with_worker(scenario.snapshot.clone(), 6).await;
        assert_eq!(
            host.negotiated_minor(CAPABILITY_ID, generation),
            Some(6),
            "{}: ABI 1.6",
            scenario.id
        );
        let before = worker.calls();
        for observation in &scenario.observations {
            let projected = call_host_with_request(&host, &observation.request).await;
            assert_projected_matches_observed(
                &projected,
                &observation.response,
                &format!("{}::{}", scenario.id, observation.id),
            );
        }
        let expected_dispatched = scenario
            .observations
            .iter()
            .filter(|observation| observation.request.auth.is_some())
            .count();
        assert_eq!(
            worker.calls() - before,
            expected_dispatched,
            "{}: only authenticated fixture requests reach the worker",
            scenario.id
        );
        assert_eq!(
            worker.mutations(),
            0,
            "{}: no mutation handler call",
            scenario.id
        );
        dispatched += worker.calls() - before;
    }
    dispatched
}

fn assert_valid_scenario(scenario: &ShadowScenario) {
    validate_snapshot(&scenario.snapshot)
        .unwrap_or_else(|error| panic!("{}: snapshot invalid: {error}", scenario.id));
    assert!(
        !scenario.observations.is_empty(),
        "{}: observations",
        scenario.id
    );
    let serialized = serde_json::to_string(&scenario.snapshot).unwrap();
    for forbidden in [
        "lease_token",
        "token_digest",
        "Bearer ",
        "fixture-user-secret",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "{}: snapshot leaked {forbidden}",
            scenario.id
        );
    }
}

fn scenario<'a>(fixture: &'a ShadowObservationsFixture, id: &str) -> &'a ShadowScenario {
    fixture
        .scenarios
        .iter()
        .find(|scenario| scenario.id == id)
        .unwrap_or_else(|| panic!("missing scenario {id}"))
}

fn response_for<'a>(scenario: &'a ShadowScenario, id: &str) -> &'a ShadowObservedResponse {
    &scenario
        .observations
        .iter()
        .find(|observation| observation.id == id)
        .unwrap_or_else(|| panic!("missing observation {}::{id}", scenario.id))
        .response
}

fn assert_captured_statuses(fixture: &ShadowObservationsFixture) {
    let active = scenario(fixture, "active-continue-watching-and-playback");
    let items = response_for(active, "continue-watching-allowed").body["items"]
        .as_array()
        .unwrap();
    let titles: Vec<&str> = items
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["Fixture Feature B", "Fixture Feature C", "Fixture Feature A"],
        "continue-watching filters expired/revoked/stale/no-grant/watched/zero entries and orders newest first"
    );
    assert_eq!(
        response_for(active, "continue-watching-allowed").status,
        200
    );
    assert_eq!(
        response_for(active, "continue-watching-allowed")
            .cache_control
            .as_deref(),
        Some("no-store")
    );
    let playback = response_for(active, "playback-allowed");
    assert_eq!(playback.status, 200);
    assert_eq!(playback.cache_control.as_deref(), Some("no-store"));
    assert_eq!(playback.body["state"], "paused");
    assert_eq!(playback.body["generation"], 1);
    assert_eq!(playback.body["sequence"], 2);
    assert_eq!(playback.body["position_ms"], 7500);
    assert_eq!(playback.body["active"], true);
    assert_eq!(playback.body["expired"], false);
    assert!(playback.body.get("lease_token").is_none());
    assert!(!playback.body.to_string().contains("lease"));

    let admin = response_for(active, "playback-admin-allowed");
    assert_eq!(admin.status, 200);
    assert_eq!(admin.body, playback.body);
    assert_eq!(
        response_for(active, "continue-watching-admin-allowed").body,
        response_for(active, "continue-watching-allowed").body
    );

    for id in [
        "continue-watching-unauthenticated",
        "playback-unauthenticated",
    ] {
        let response = response_for(active, id);
        assert_eq!(response.status, 401, "{id}");
        assert_eq!(response.cache_control, None, "{id}");
        assert_eq!(
            response.body,
            json!({"error": "Authentication required", "auth_enabled": true})
        );
    }
    for id in ["continue-watching-write-only", "playback-write-only"] {
        let response = response_for(active, id);
        assert_eq!(response.status, 403, "{id}");
        assert_eq!(response.cache_control, None, "{id}");
        assert_eq!(
            response.body,
            json!({"detail": {"code": "insufficient_scope", "message": "Scope 'read' required"}})
        );
    }
    for id in ["continue-watching-wrong-user", "playback-wrong-user"] {
        assert_eq!(response_for(active, id).status, 403, "{id}");
        assert_eq!(
            response_for(active, id).body,
            json!({"detail": "Media playback is not bound to this authenticated user"})
        );
    }
    assert_eq!(
        response_for(active, "playback-missing-session-id").status,
        422
    );
    assert_eq!(
        response_for(active, "playback-empty-session-id").status,
        422
    );
    assert_eq!(
        response_for(active, "playback-duplicate-session-id").status,
        422
    );
    assert_eq!(
        response_for(active, "playback-control-char-session").status,
        422
    );
    assert_eq!(response_for(active, "playback-unknown-session").status, 404);

    assert_eq!(
        response_for(
            scenario(fixture, "revoked-grant"),
            "continue-watching-after-grant-revocation"
        )
        .body,
        json!({"items": []})
    );
    assert_eq!(
        response_for(
            scenario(fixture, "revoked-grant"),
            "playback-after-grant-revocation"
        )
        .status,
        404
    );
    assert_eq!(
        response_for(
            scenario(fixture, "expired-grant"),
            "continue-watching-after-grant-expiry"
        )
        .body,
        json!({"items": []})
    );
    assert_eq!(
        response_for(
            scenario(fixture, "expired-grant"),
            "playback-after-grant-expiry"
        )
        .status,
        404
    );
    assert_eq!(
        response_for(
            scenario(fixture, "stale-grant"),
            "playback-after-grant-replacement"
        )
        .status,
        409
    );
    assert_eq!(
        response_for(
            scenario(fixture, "stale-grant"),
            "continue-watching-after-grant-replacement"
        )
        .body["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        response_for(
            scenario(fixture, "stale-offer"),
            "playback-after-offer-revision"
        )
        .status,
        409
    );
    assert_eq!(
        response_for(
            scenario(fixture, "expired-lease"),
            "playback-after-lease-expiry"
        )
        .status,
        409
    );
    assert_eq!(
        response_for(
            scenario(fixture, "expired-lease"),
            "playback-after-lease-expiry"
        )
        .body,
        json!({"detail": "Playback session has expired"})
    );
    assert_eq!(
        response_for(
            scenario(fixture, "process-restart"),
            "playback-after-process-restart"
        )
        .status,
        404
    );
    let restarted_items = response_for(
        scenario(fixture, "process-restart"),
        "continue-watching-after-process-restart",
    )
    .body["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(restarted_items.len(), 1);
    assert_eq!(restarted_items[0]["position_ms"], 7500);

    let progress = scenario(fixture, "provider-progress-and-viewer-scope");
    let baseline = response_for(progress, "progress-native-and-provider");
    assert_eq!(baseline.status, 200);
    assert_eq!(baseline.cache_control, None);
    assert_eq!(baseline.body["progress"]["position_ms"], 4200);
    assert_eq!(baseline.body["progress"]["duration_ms"], 12000);
    assert_eq!(baseline.body["progress"]["watched"], false);
    assert_eq!(
        baseline.body["progress"]["principal_scope"],
        "viewer:fixture-user-1"
    );
    assert_eq!(baseline.body["provider_progress"]["source"], "jellyfin");
    assert_eq!(baseline.body["provider_progress"]["position_ms"], 1234);
    assert_eq!(baseline.body["provider_progress"]["duration_ms"], 12000);
    assert_eq!(baseline.body["provider_progress"]["watched"], false);
    assert_eq!(baseline.body["provider_progress"]["source_revision"], "r7");
    assert_eq!(
        baseline.body["provider_progress"]["observed_at"],
        "2026-12-20T00:00:00+00:00"
    );
    let native_only = response_for(progress, "progress-native-only-without-provider-id");
    assert_eq!(native_only.status, 200);
    assert_eq!(native_only.cache_control, None);
    assert_eq!(native_only.body["progress"]["position_ms"], 4200);
    assert_eq!(native_only.body["provider_progress"], Value::Null);
    let provider_only = response_for(progress, "progress-provider-only-missing-native-edition");
    assert_eq!(provider_only.status, 200);
    assert_eq!(provider_only.cache_control, None);
    assert_eq!(provider_only.body["progress"], Value::Null);
    assert_eq!(provider_only.body["provider_progress"]["position_ms"], 1234);
    let wrong_work = response_for(progress, "progress-provider-wrong-work");
    assert_eq!(wrong_work.body["progress"]["position_ms"], 4200);
    assert_eq!(wrong_work.body["provider_progress"], Value::Null);
    let played = response_for(progress, "progress-played-provider");
    assert_eq!(played.body["progress"], Value::Null);
    assert_eq!(played.body["provider_progress"]["watched"], true);
    assert_eq!(played.body["provider_progress"]["position_ms"], 12000);
    assert_eq!(played.body["provider_progress"]["duration_ms"], 12000);
    let played_empty = response_for(progress, "progress-played-empty-provider");
    assert_eq!(played_empty.body["provider_progress"]["watched"], true);
    assert_eq!(played_empty.body["provider_progress"]["position_ms"], 0);
    assert_eq!(
        played_empty.body["provider_progress"]["duration_ms"],
        Value::Null
    );
    let clamped = response_for(progress, "progress-min-clamped-provider");
    assert_eq!(clamped.body["provider_progress"]["position_ms"], 12000);
    assert_eq!(clamped.body["provider_progress"]["duration_ms"], 12000);
    assert_eq!(clamped.body["provider_progress"]["watched"], false);
    for id in [
        "progress-zero-provider-hidden",
        "progress-negative-ticks-provider-hidden",
        "progress-stale-provider-hidden",
        "progress-missing-userdata-provider-hidden",
        "progress-other-viewer-data-isolated",
        "progress-unknown-work",
    ] {
        let hidden = response_for(progress, id);
        assert_eq!(hidden.status, 200, "{id}");
        assert_eq!(hidden.cache_control, None, "{id}");
        assert_eq!(hidden.body["progress"], Value::Null, "{id}");
        assert_eq!(hidden.body["provider_progress"], Value::Null, "{id}");
    }
    for id in [
        "progress-whitespace-trimmed",
        "progress-duplicate-query-last-wins",
        "progress-admin-allowed",
    ] {
        let response = response_for(progress, id);
        assert_eq!(response.status, 200, "{id}");
        assert_eq!(response.cache_control, None, "{id}");
        assert_eq!(response.body, baseline.body, "{id}");
    }
    for id in [
        "progress-unauthenticated",
        "progress-write-only",
        "progress-wrong-user",
        "progress-missing-work-id",
        "progress-missing-edition-id",
        "progress-empty-work-id",
        "progress-whitespace-work-id",
        "progress-work-id-too-long",
        "progress-provider-item-id-too-long",
    ] {
        assert_eq!(response_for(progress, id).cache_control, None, "{id}");
    }
    assert_eq!(
        response_for(progress, "progress-unauthenticated").status,
        401
    );
    assert_eq!(response_for(progress, "progress-write-only").status, 403);
    let wrong_user = response_for(progress, "progress-wrong-user");
    assert_eq!(wrong_user.status, 403);
    assert_eq!(
        wrong_user.body,
        json!({"detail": "Media progress is not bound to this authenticated user"})
    );
    let invalid_bounds =
        json!({"detail": "work_id and edition_id must contain 1 to 256 characters"});
    for id in [
        "progress-missing-work-id",
        "progress-missing-edition-id",
        "progress-empty-work-id",
        "progress-whitespace-work-id",
        "progress-work-id-too-long",
    ] {
        let response = response_for(progress, id);
        assert_eq!(response.status, 422, "{id}");
        assert_eq!(response.body, invalid_bounds, "{id}");
    }
    let too_long_provider = response_for(progress, "progress-provider-item-id-too-long");
    assert_eq!(too_long_provider.status, 422);
    assert_eq!(
        too_long_provider.body,
        json!({"detail": "provider_item_id must contain at most 256 characters"})
    );
}

#[tokio::test]
async fn checked_in_shadow_observations_match_real_host_abi16_projection() {
    let fixture_path = harness_path("fixtures/shadow-read-observations.json");
    let fixture = parse_json_file::<ShadowObservationsFixture>(&fixture_path)
        .expect("checked-in shadow fixture parses strictly");
    assert_valid_fixture_envelope(&fixture);
    assert_eq!(fixture.scenarios.len(), 8);
    assert_eq!(
        fixture
            .scenarios
            .iter()
            .map(|scenario| scenario.observations.len())
            .sum::<usize>(),
        52
    );
    assert_captured_statuses(&fixture);
    let dispatched = assert_fixture_matches_host(&fixture).await;
    assert_eq!(dispatched, 49, "unauthenticated calls never dispatch");
}

#[tokio::test]
async fn checked_in_provenance_hashes_are_informational_not_behavior_keys() {
    let fixture_path = harness_path("fixtures/shadow-read-observations.json");
    let mut fixture = parse_json_file::<ShadowObservationsFixture>(&fixture_path)
        .expect("checked-in shadow fixture parses strictly");
    // An unrelated controller/api.py line edit changes its source hash and
    // must not fail checked-in behavioral comparison. Recorded hashes are
    // shape-checked provenance only; the live capture test compares current
    // controller behavior separately.
    fixture
        .provenance
        .source_sha256
        .insert("controller/api.py".to_string(), "0".repeat(64));
    assert_valid_fixture_envelope(&fixture);
    let dispatched = assert_fixture_matches_host(&fixture).await;
    assert_eq!(dispatched, 49);
}

#[tokio::test]
async fn progress_cross_viewer_isolation_binding_and_malformed_snapshot_fail_closed() {
    let fixture = parse_json_file::<ShadowObservationsFixture>(&harness_path(
        "fixtures/shadow-read-observations.json",
    ))
    .expect("checked-in shadow fixture parses strictly");
    let progress = scenario(&fixture, "provider-progress-and-viewer-scope");
    let obs = &progress
        .observations
        .iter()
        .find(|observation| observation.id == "progress-native-and-provider")
        .unwrap();
    let query = obs.request.query.clone();
    let auth_desc = obs.request.auth.as_ref().unwrap();
    let current_auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some(auth_desc.principal_kind.clone()),
        principal_id: Some(auth_desc.principal_id.clone()),
        auth_method: Some(auth_desc.auth_method.clone()),
        scopes: auth_desc.scopes.clone(),
    };

    // Inject another viewer's native progress, provider item with the same
    // provider item id, and a provider-only item into the snapshot. The
    // configured viewer must still see only its own rows.
    let mut snapshot = progress.snapshot.clone();
    let other_scope = "viewer:fixture-user-2";
    let mut other_progress = snapshot
        .progress
        .iter()
        .find(|row| row.work_id == "movie:tmdb:3001" && row.edition_id == "jellyfin:fx-pp-edge")
        .unwrap()
        .clone();
    other_progress.principal_scope = other_scope.to_string();
    other_progress.position_ms = 9_999;
    other_progress.updated_at = "2026-12-24T05:44:00.000000+00:00".to_string();
    other_progress.updated_at_ms = 1;
    snapshot.progress.push(other_progress);
    let current_item = snapshot
        .catalog_items
        .iter()
        .find(|item| item.provider == "jellyfin" && item.provider_item_id == "fx-pp-edge")
        .unwrap()
        .clone();
    let mut other_item = current_item.clone();
    other_item.principal_scope = other_scope.to_string();
    other_item.provider_user_data = Some(ShadowProviderUserData {
        played: true,
        position_ticks: Some(9_000_000),
    });
    snapshot.catalog_items.push(other_item.clone());
    let mut other_only_item = current_item;
    other_only_item.principal_scope = other_scope.to_string();
    other_only_item.provider_item_id = "fx-pp-other".to_string();
    other_only_item.work_id = "movie:tmdb:3999".to_string();
    other_only_item.edition_id = "jellyfin:fx-pp-other".to_string();
    other_only_item.title = "Other Viewer Only".to_string();
    other_only_item.provider_user_data = Some(ShadowProviderUserData {
        played: false,
        position_ticks: Some(20_000_000),
    });
    other_only_item.provider_runtime_ticks = Some(200_000_000);
    snapshot.catalog_items.push(other_only_item);
    validate_snapshot(&snapshot).expect("scoped keys remain unique and valid");

    let projected = project_progress(&snapshot, &current_auth, &query);
    assert_projected_matches_observed(&projected, &obs.response, "cross-viewer current scope");
    let (host, worker, _generation) = host_with_worker(snapshot.clone(), 6).await;
    let via_host = call_host_with_request(&host, &obs.request).await;
    assert_projected_matches_observed(&via_host, &obs.response, "cross-viewer host projection");
    assert_eq!(worker.calls(), 1);
    assert_eq!(worker.mutations(), 0);

    let other_query = "work_id=movie%3Atmdb%3A3999&edition_id=jellyfin%3Afx-pp-other&provider_item_id=fx-pp-other";
    let other_project = project_progress(&snapshot, &current_auth, other_query);
    assert_eq!(other_project.status, 200);
    assert_eq!(other_project.cache_control, None);
    assert_eq!(
        other_project.body,
        json!({"progress": null, "provider_progress": null})
    );
    let other_request = ShadowRequest {
        method: "GET".to_string(),
        path: "/api/v1/media/progress".to_string(),
        query: other_query.to_string(),
        auth: obs.request.auth.clone(),
    };
    let other_host = call_host_with_request(&host, &other_request).await;
    assert_eq!(other_host.status, 200);
    assert_eq!(other_host.cache_control, None);
    assert_eq!(
        other_host.body,
        json!({"progress": null, "provider_progress": null})
    );
    assert_eq!(worker.calls(), 2);

    let wrong_auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some("user".to_string()),
        principal_id: Some("fixture-user-2".to_string()),
        auth_method: Some("jwt".to_string()),
        scopes: vec!["read".to_string()],
    };
    let denied = project_progress(&snapshot, &wrong_auth, &query);
    assert_eq!(denied.status, 403);
    assert_eq!(denied.cache_control, None);
    assert_eq!(
        denied.body,
        json!({"detail": "Media progress is not bound to this authenticated user"})
    );
    let mut wrong_request = obs.request.clone();
    wrong_request.auth = Some(ShadowAuthDescriptor {
        principal_kind: "user".to_string(),
        principal_id: "fixture-user-2".to_string(),
        scopes: vec!["read".to_string()],
        auth_method: "jwt".to_string(),
    });
    let wrong_host = call_host_with_request(&host, &wrong_request).await;
    assert_eq!(wrong_host.status, 403);
    assert_eq!(wrong_host.cache_control, None);
    assert_eq!(
        wrong_host.body,
        json!({"detail": "Media progress is not bound to this authenticated user"})
    );
    assert_eq!(worker.calls(), 3);
    assert_eq!(worker.mutations(), 0);

    // A malformed progress snapshot fails closed with 503, not a fabricated 200.
    let mut malformed = snapshot.clone();
    let edge = malformed
        .catalog_items
        .iter_mut()
        .find(|item| item.provider_item_id == "fx-pp-edge" && item.principal_scope != other_scope)
        .unwrap();
    edge.observed_at = None;
    assert!(validate_snapshot(&malformed).is_err());
    let failed = project_progress(&malformed, &current_auth, &query);
    assert_eq!(failed.status, 503);
    assert_eq!(failed.cache_control, None);
    assert_eq!(
        failed.body,
        json!({"detail": "Media progress is unavailable"})
    );
}

#[tokio::test]
async fn live_python_controller_capture_matches_host_abi16_projection() {
    let script = harness_path("scripts/shadow_controller_capture.py");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string());
    let output = Command::new(&python)
        .arg(&script)
        .output()
        .expect("python3 launches local shadow capture");
    assert!(
        output.status.success(),
        "shadow controller capture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = std::str::from_utf8(&output.stdout).expect("capture output is UTF-8");
    assert!(!stdout.contains("\"lease_token\""));
    assert!(!stdout.contains("Bearer "));
    let value = strict_parse(stdout).expect("capture output is strict JSON");
    let fixture: ShadowObservationsFixture =
        serde_json::from_value(value).expect("capture output matches fixture schema");
    assert_valid_fixture_envelope(&fixture);
    assert_captured_statuses(&fixture);
    assert_fixture_matches_host(&fixture).await;
    // The shipped fixture is a captured sanitized sample; the live controller
    // run above is compared to the same Rust projection independently.
    let checked_in = parse_json_file::<ShadowObservationsFixture>(&harness_path(
        "fixtures/shadow-read-observations.json",
    ))
    .unwrap();
    assert_eq!(
        checked_in.scenarios.len(),
        fixture.scenarios.len(),
        "captured fixture scenario coverage stays paired with live capture"
    );
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NegativeFixture {
    schema: String,
    purpose: String,
    base_snapshot: ShadowSnapshot,
    projection_cases: Vec<ProjectionCase>,
    snapshot_rejections: Vec<SnapshotRejection>,
    mutation_routes: Vec<MutationRoute>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectionCase {
    id: String,
    mutations: Vec<Value>,
    requests: Vec<NegativeRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NegativeRequest {
    request: ShadowRequest,
    expected: ShadowObservedResponse,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotRejection {
    id: String,
    mutations: Vec<Value>,
    expected_error: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MutationRoute {
    id: String,
    method: String,
    path: String,
    expected_route_lookup: String,
    expected_status: u16,
}

fn mutation_str<'a>(mutation: &'a Value, key: &str) -> &'a str {
    mutation
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("mutation missing string {key}: {mutation}"))
}

fn mutation_u64(mutation: &Value, key: &str) -> u64 {
    mutation
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("mutation missing integer {key}: {mutation}"))
}

fn mutation_i64(mutation: &Value, key: &str) -> i64 {
    mutation
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or_else(|| panic!("mutation missing integer {key}: {mutation}"))
}

fn mutation_bool(mutation: &Value, key: &str) -> bool {
    mutation
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| panic!("mutation missing bool {key}: {mutation}"))
}

fn apply_mutations(snapshot: &mut ShadowSnapshot, mutations: &[Value]) {
    for mutation in mutations {
        let op = mutation_str(mutation, "op");
        match op {
            "set_grant_revoked" => {
                let grant_id = mutation_str(mutation, "grant_id");
                let grant = snapshot
                    .offer_grants
                    .iter_mut()
                    .find(|grant| grant.grant_id == grant_id)
                    .unwrap();
                grant.revoked_at_ms = Some(mutation_i64(mutation, "revoked_at_ms"));
            }
            "set_grant_valid_until" => {
                let grant_id = mutation_str(mutation, "grant_id");
                let grant = snapshot
                    .offer_grants
                    .iter_mut()
                    .find(|grant| grant.grant_id == grant_id)
                    .unwrap();
                grant.valid_until_ms = Some(mutation_i64(mutation, "valid_until_ms"));
            }
            "set_grant_window" => {
                let grant_id = mutation_str(mutation, "grant_id");
                let grant = snapshot
                    .offer_grants
                    .iter_mut()
                    .find(|grant| grant.grant_id == grant_id)
                    .unwrap();
                grant.valid_from_ms = Some(mutation_i64(mutation, "valid_from_ms"));
                grant.valid_until_ms = Some(mutation_i64(mutation, "valid_until_ms"));
            }
            "set_grant_permissions" => {
                let grant_id = mutation_str(mutation, "grant_id");
                let permissions = mutation["permissions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|value| value.as_str().unwrap().to_string())
                    .collect();
                let grant = snapshot
                    .offer_grants
                    .iter_mut()
                    .find(|grant| grant.grant_id == grant_id)
                    .unwrap();
                grant.permissions = permissions;
            }
            "add_grant" => {
                let grant: ShadowOfferGrant =
                    serde_json::from_value(mutation["grant"].clone()).unwrap();
                snapshot.offer_grants.push(grant);
            }
            "set_session_binding_fingerprint" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.offer_binding_fingerprint =
                    mutation_str(mutation, "fingerprint").to_string();
            }
            "set_session_expired" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.expired = mutation_bool(mutation, "expired");
                session.active = mutation_bool(mutation, "active");
            }
            "set_session_invalidated" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.invalidated = mutation_bool(mutation, "invalidated");
                session.active = mutation_bool(mutation, "active");
            }
            "set_session_principal_user" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.principal_user_id = mutation_str(mutation, "principal_user_id").to_string();
            }
            "set_session_state" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.state = mutation_str(mutation, "state").to_string();
            }
            "set_session_generation" => {
                let session_id = mutation_str(mutation, "session_id");
                let session = snapshot
                    .playback_sessions
                    .iter_mut()
                    .find(|session| session.session_id == session_id)
                    .unwrap();
                session.generation = mutation_u64(mutation, "generation");
            }
            "clear_sessions" => snapshot.playback_sessions.clear(),
            "duplicate_session" => {
                let copy = snapshot.playback_sessions[0].clone();
                snapshot.playback_sessions.push(copy);
            }
            "set_catalog_freshness" => {
                let item_id = mutation_str(mutation, "provider_item_id");
                let item = snapshot
                    .catalog_items
                    .iter_mut()
                    .find(|item| item.provider_item_id == item_id)
                    .unwrap();
                item.freshness = mutation_str(mutation, "freshness").to_string();
            }
            "set_offer_times" => {
                let offer_id = mutation_str(mutation, "offer_id");
                let offer = snapshot
                    .delivery_offers
                    .iter_mut()
                    .find(|offer| offer.offer_id == offer_id)
                    .unwrap();
                offer.observed_at_ms = mutation_i64(mutation, "observed_at_ms");
                offer.evidence_observed_at_ms =
                    Some(mutation_i64(mutation, "evidence_observed_at_ms"));
            }
            "set_offer_revision" => {
                let offer_id = mutation_str(mutation, "offer_id");
                let offer = snapshot
                    .delivery_offers
                    .iter_mut()
                    .find(|offer| offer.offer_id == offer_id)
                    .unwrap();
                offer.source_revision = mutation_str(mutation, "source_revision").to_string();
                offer.evidence_source_revision =
                    Some(mutation_str(mutation, "evidence_source_revision").to_string());
            }
            "set_offer_evidence_kind" => {
                let offer_id = mutation_str(mutation, "offer_id");
                let offer = snapshot
                    .delivery_offers
                    .iter_mut()
                    .find(|offer| offer.offer_id == offer_id)
                    .unwrap();
                offer.evidence_kind = Some(mutation_str(mutation, "evidence_kind").to_string());
            }
            "set_offer_readiness" => {
                let offer_id = mutation_str(mutation, "offer_id");
                let offer = snapshot
                    .delivery_offers
                    .iter_mut()
                    .find(|offer| offer.offer_id == offer_id)
                    .unwrap();
                offer.readiness = mutation_str(mutation, "readiness").to_string();
            }
            "set_offer_fingerprint" => {
                let offer_id = mutation_str(mutation, "offer_id");
                let offer = snapshot
                    .delivery_offers
                    .iter_mut()
                    .find(|offer| offer.offer_id == offer_id)
                    .unwrap();
                offer.offer_fingerprint = mutation_str(mutation, "offer_fingerprint").to_string();
            }
            "duplicate_offer" => {
                let copy = snapshot.delivery_offers[0].clone();
                snapshot.delivery_offers.push(copy);
            }
            "duplicate_catalog" => {
                let copy = snapshot.catalog_items[0].clone();
                snapshot.catalog_items.push(copy);
            }
            "set_progress_watched" => {
                let work_id = mutation_str(mutation, "work_id");
                let edition_id = mutation_str(mutation, "edition_id");
                let progress = snapshot
                    .progress
                    .iter_mut()
                    .find(|progress| {
                        progress.work_id == work_id && progress.edition_id == edition_id
                    })
                    .unwrap();
                progress.watched = mutation_bool(mutation, "watched");
            }
            "set_progress_position" => {
                let work_id = mutation_str(mutation, "work_id");
                let edition_id = mutation_str(mutation, "edition_id");
                let progress = snapshot
                    .progress
                    .iter_mut()
                    .find(|progress| {
                        progress.work_id == work_id && progress.edition_id == edition_id
                    })
                    .unwrap();
                progress.position_ms = mutation_u64(mutation, "position_ms");
            }
            "set_progress_duration" => {
                let work_id = mutation_str(mutation, "work_id");
                let edition_id = mutation_str(mutation, "edition_id");
                let progress = snapshot
                    .progress
                    .iter_mut()
                    .find(|progress| {
                        progress.work_id == work_id && progress.edition_id == edition_id
                    })
                    .unwrap();
                progress.duration_ms = mutation_u64(mutation, "duration_ms");
            }
            other => panic!("unsupported negative fixture mutation {other}"),
        }
    }
}

fn load_negative_fixture() -> NegativeFixture {
    let fixture =
        parse_json_file::<NegativeFixture>(&harness_path("fixtures/shadow-negative-fixtures.json"))
            .expect("negative shadow fixture parses strictly");
    assert_eq!(fixture.schema, NEGATIVE_SCHEMA);
    assert!(fixture.purpose.contains("negative"));
    validate_snapshot(&fixture.base_snapshot).unwrap();
    fixture
}

#[tokio::test]
async fn deterministic_negative_snapshot_and_projection_fixtures_fail_closed() {
    let fixture = load_negative_fixture();
    assert_eq!(fixture.projection_cases.len(), 22);
    assert_eq!(fixture.snapshot_rejections.len(), 14);

    for case in &fixture.projection_cases {
        let mut snapshot = fixture.base_snapshot.clone();
        apply_mutations(&mut snapshot, &case.mutations);
        validate_snapshot(&snapshot)
            .unwrap_or_else(|error| panic!("{}: mutated snapshot invalid: {error}", case.id));
        let (host, worker, _) = host_with_worker(snapshot.clone(), 6).await;
        for request in &case.requests {
            let projected = call_host_with_request(&host, &request.request).await;
            assert_projected_matches_observed(
                &projected,
                &request.expected,
                &format!("negative::{}", case.id),
            );
        }
        assert_eq!(
            worker.calls(),
            case.requests
                .iter()
                .filter(|request| request.request.auth.is_some())
                .count(),
            "{}: dispatch count",
            case.id
        );
        assert_eq!(worker.mutations(), 0, "{}: no mutation attempt", case.id);
    }

    for case in &fixture.snapshot_rejections {
        let mut snapshot = fixture.base_snapshot.clone();
        apply_mutations(&mut snapshot, &case.mutations);
        let error = validate_snapshot(&snapshot)
            .expect_err(&format!("{}: malformed snapshot accepted", case.id));
        assert!(
            error.contains(&case.expected_error),
            "{}: {error:?} does not contain {:?}",
            case.id,
            case.expected_error
        );
        // A malformed snapshot must never yield a fabricated 200 even if a
        // worker is attached with it.
        let auth = ShadowCallAuth {
            authenticated: true,
            principal_kind: Some("user".to_string()),
            principal_id: Some(snapshot.viewer.principal_user_id.clone()),
            auth_method: Some("jwt".to_string()),
            scopes: vec!["read".to_string()],
        };
        let cw = project_continue_watching(&snapshot, &auth);
        assert_eq!(cw.status, 503, "{}: fail-closed continue-watching", case.id);
        let pb = project_playback(&snapshot, &auth, "session_id=session-neg-1");
        assert_eq!(pb.status, 503, "{}: fail-closed playback", case.id);
    }
}

#[tokio::test]
async fn abi16_host_rejects_all_mutation_routes_without_worker_effects() {
    let fixture = load_negative_fixture();
    assert_eq!(fixture.mutation_routes.len(), 25);
    let (host, worker, generation) = host_with_worker(fixture.base_snapshot.clone(), 6).await;
    assert_eq!(
        host.negotiated_minor(CAPABILITY_ID, generation),
        Some(6),
        "real host/worker negotiated ABI 1.6"
    );
    let manifest = host.serving_manifest(CAPABILITY_ID, generation).unwrap();
    assert_eq!(manifest.contract.major, 1);
    assert_eq!(manifest.contract.minor, 6);
    assert_eq!(manifest.routes.len(), 3);
    for route in &manifest.routes {
        assert_eq!(route.methods, vec![Method::Get]);
        assert_eq!(route.scope, Some(Scope::Read));
        assert!(!route.is_unauthenticated());
        assert!(!route.is_write_route());
    }

    let auth = Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("fixture-user-1").unwrap(),
        },
        scopes: vec![Scope::Admin],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    };
    // An allowed read reaches the worker once and establishes a baseline.
    let allowed = HttpCall {
        method: Method::Get,
        path: "/api/v1/media/continue-watching".to_string(),
        query: String::new(),
        headers: Vec::new(),
        body: CallBody::Empty,
        content_length: None,
        auth: Some(auth.clone()),
        request_id: None,
        upgrade: false,
        client_cert: None,
    };
    let projected = outcome_to_projected(host.http(allowed).await);
    assert_eq!(projected.status, 200);
    assert_eq!(projected.cache_control.as_deref(), Some("no-store"));
    assert_eq!(worker.calls(), 1);
    let baseline_snapshot = serde_json::to_value(&worker.snapshot).unwrap();

    for case in &fixture.mutation_routes {
        let method = Method::parse(&case.method).unwrap();
        let lookup = host.route_owner(method, &case.path);
        let actual_lookup = match lookup {
            RouteLookup::NotFound => "not_found",
            RouteLookup::MethodNotAllowed => "method_not_allowed",
            other => panic!("{}: mutation route resolved: {other:?}", case.id),
        };
        assert_eq!(
            actual_lookup, case.expected_route_lookup,
            "{}: route lookup",
            case.id
        );
        let call = HttpCall {
            method,
            path: case.path.clone(),
            query: String::new(),
            headers: Vec::new(),
            body: CallBody::Empty,
            content_length: None,
            auth: Some(auth.clone()),
            request_id: None,
            upgrade: false,
            client_cert: None,
        };
        let outcome = host.http(call).await;
        let status = match outcome {
            HttpOutcome::NotFound => 404,
            HttpOutcome::MethodNotAllowed => 405,
            other => panic!(
                "{}: mutation was dispatched or changed outcome: {other:?}",
                case.id
            ),
        };
        assert_eq!(status, case.expected_status, "{}: status", case.id);
        assert_eq!(worker.calls(), 1, "{}: no worker handler call", case.id);
        assert_eq!(worker.mutations(), 0, "{}: no mutation attempt", case.id);
        assert_eq!(
            serde_json::to_value(&worker.snapshot).unwrap(),
            baseline_snapshot,
            "{}: snapshot unchanged (no effects)",
            case.id
        );
    }
    assert_eq!(worker.calls(), 1);
    assert_eq!(worker.mutations(), 0);

    // ABI gate: a 1.6 manifest is refused by a 1.5 core in the same harness.
    let (doc16, public_key) = signed_manifest(6);
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".to_string(),
        key_id: SIGNING_KEY_ID.to_string(),
        public_key,
    }])
    .unwrap();
    let host15 = Host::new(
        HostConfig::new(core_at(5)),
        verifier,
        Arc::new(NoCoreService),
    );
    let error = host15
        .admit(&doc16)
        .expect_err("ABI 1.6 manifest must not be admitted by a 1.5 core");
    assert!(
        error.to_string().contains("not served by core 1.5"),
        "{error}"
    );
}

#[test]
fn strict_query_decode_and_identifier_edges_are_deterministic() {
    use ozma_media_parity::shadow::query_values;
    assert_eq!(
        query_values("session_id=session-neg-1", "session_id"),
        vec!["session-neg-1"]
    );
    assert_eq!(
        query_values("x=1&session_id=a+b%3A1&session_id=", "session_id"),
        vec!["a b:1", ""]
    );
    assert!(query_values("", "session_id").is_empty());
    // Mutation of a projected response is detected by the differential helper.
    let fixture = load_negative_fixture();
    let auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some("user".to_string()),
        principal_id: Some("fixture-user-1".to_string()),
        auth_method: Some("jwt".to_string()),
        scopes: vec!["read".to_string()],
    };
    let projected = project_playback(&fixture.base_snapshot, &auth, "session_id=session-neg-1");
    let expected = ShadowObservedResponse {
        status: 200,
        cache_control: Some("no-store".to_string()),
        body: projected.body.clone(),
    };
    assert_projected_matches_observed(&projected, &expected, "baseline");
    let mut tampered = expected.clone();
    tampered.status = 409;
    assert!(std::panic::catch_unwind(|| {
        assert_projected_matches_observed(&projected, &tampered, "tampered-status");
    })
    .is_err());
    let mut tampered_body = expected;
    tampered_body.body["state"] = json!("playing");
    assert!(std::panic::catch_unwind(|| {
        assert_projected_matches_observed(&projected, &tampered_body, "tampered-body");
    })
    .is_err());
}
