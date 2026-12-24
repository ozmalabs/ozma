// SPDX-License-Identifier: AGPL-3.0-only
//! MEDIA-JF-STREAM-CRED: observe what reaches an ABI 1.6 worker after controller dispatch.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::{body::Body, extract::ConnectInfo, http::Request};
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::edge::Edge;
use ozma_capability::host::{Host, HostConfig, NoCoreService};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::set::RoutePolicy;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_controller::config::ErrorProfile;
use ozma_controller::edge::{ConnInfo, ControllerEdge, CoreAuthEdge, SplitEdge};
use ozma_controller::selection::{Gate, Implementation, RouteTable};
use ozma_controller_auth::authn::{AuthConfig, CoreAuth, NodeTokens};
use ozma_controller_keystore::{JwtKeyRing, KeyPaths};
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Default)]
struct Recorder(Mutex<Vec<HttpRequest>>);

#[async_trait]
impl Capability for Recorder {
    async fn http(&self, request: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        // Only the sanitized fixture markers have meaning here. Never consult raw transport.
        let credentials = request.context.credentials.as_deref().unwrap_or_default();
        let ticket = credentials
            .iter()
            .any(|c| c.name == "api_key" && c.value == "<ticket>");
        let header = credentials.iter().find(|c| c.name != "api_key");
        let allowed = ticket
            || header.is_some_and(|c| match c.name.as_str() {
                "x-emby-token" => c.value == "<media-browser-token>",
                "authorization" => {
                    c.value.starts_with("MediaBrowser ")
                        && c.value.ends_with("Token=\"<media-browser-token>\"")
                }
                _ => false,
            });
        self.0.lock().unwrap().push(request);
        Ok(if allowed {
            HttpResponse::new(206, Bytes::from_static(b"fixture"))
        } else {
            HttpResponse::new(401, Bytes::new())
        })
    }
}

struct NoTokens;
impl NodeTokens for NoTokens {
    fn find_by_token(&self, _: &str) -> Option<String> {
        None
    }
}

fn controller(
    host: Host,
    manifest: Arc<ozma_capability::manifest::Manifest>,
    dir: &std::path::Path,
) -> axum::Router {
    let paths = KeyPaths::in_dir(dir);
    let auth = CoreAuth::new(
        AuthConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(ozma_controller_auth::users::UserStore::open(
            dir.join("users.json"),
        )),
        Arc::new(JwtKeyRing::open(&paths).unwrap()),
        Arc::new(
            ozma_controller_keystore::revocation::RevocationList::open(paths.jwt_revocations())
                .unwrap(),
        ),
        Arc::new(ozma_controller_auth::sessions::SessionStore::new(60)),
        Arc::new(NoTokens),
    );
    let edge = Edge::new(
        host,
        Arc::new(ozma_controller_auth::CoreAuthenticator(auth.clone())),
    );
    let legacy = ozma_controller::legacy::document(&ozma_controller::legacy::launcher_digest())
        .unwrap()
        .manifest;
    let gate = Arc::new(Gate::default());
    gate.open(Implementation::RustInproc);
    ControllerEdge {
        core_auth: CoreAuthEdge {
            prepare: ozma_controller_auth::edge::CoreEdge::new(
                auth,
                ozma_controller_auth::legacy_policy::routes(
                    ozma_controller::legacy::ROUTE_TIMEOUT_MS,
                ),
                legacy.routes.clone(),
            ),
            local_login: None,
        },
        split: Some(SplitEdge {
            gates: Arc::new([(manifest.id.clone(), gate)].into()),
            routes: Arc::new(RouteTable::new(vec![manifest], Arc::new(legacy))),
            auth: edge.auth.clone(),
            profile: ErrorProfile::A4,
            cors: Default::default(),
        }),
        edge,
    }
    .router()
}

fn signed_probe(order: &Value) -> (ManifestDocument, ManifestVerifier) {
    let media: Value =
        serde_json::from_str(include_str!("../../capabilities/media/manifest.json")).unwrap();
    let routes = [("canonical", ""), ("emby", "/emby")].map(|(id, prefix)| {
        let path = format!("{prefix}/Videos/{{item_id}}/stream");
        let source = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == path)
            .unwrap();
        assert_eq!(source["auth"], "none");
        assert_eq!(source["credential"]["sources"], *order);
        json!({"id": id, "path": path, "methods": ["GET"], "kind": "http",
               "auth": source["auth"], "credential": source["credential"]})
    });
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": {
            "id": "probe", "version": "1.0.0", "contract": {"major": 1, "minor": 6},
            "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": "probe",
            "provides": [{"contract": "org.ozma.controller.probe", "major": 1, "minor": 0}],
            "requires": [], "resources": [], "routes": routes, "events": {"publish": [], "subscribe": []},
            "dispatch": {"template": {"id": "controller.probe", "revision": "1"}, "instance_key": "singleton"},
            "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
        },
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    })).unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", "probe-test", &[42; 32]).unwrap();
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: "probe-test".into(),
        public_key,
    }])
    .unwrap();
    (doc, verifier)
}

#[tokio::test]
async fn m0_stream_credentials_reach_worker_through_controller_router() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../docs/media-migration/m0/fixtures/rust-wire-parity.json"
    ))
    .unwrap();
    let cases = &fixture["credential_context"];
    let (doc, verifier) = signed_probe(&cases["source_order"]);
    let mut config = HostConfig::new(ozma_controller::legacy::core_descriptor());
    // The controller descriptor currently offers 1.5. Opt in only on this isolated Host.
    config.core.contract.minor = 6;
    config.route_policy = RoutePolicy::from_value(&json!({
        "unauthenticated": {"probe": {}}, "credential_routes": {"probe": ["canonical", "emby"]}
    }))
    .unwrap();
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    let ticket = host.admit(&doc).unwrap();
    let recorder = Arc::new(Recorder::default());
    host.attach_in_process_at(&ticket, recorder.clone(), 6);
    host.activate(&ticket).await.unwrap();
    assert_eq!(host.negotiated_minor("probe", ticket.generation), Some(6));
    let dir = tempfile::tempdir().unwrap();
    let router = controller(host, ticket.manifest.clone(), dir.path());
    let vectors = cases["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 12);
    for case in vectors {
        let id = &case["id"];
        let prefix = match case["alias"].as_str().unwrap() {
            "canonical" => "",
            "emby" => "/emby",
            _ => panic!("unknown alias: {id}"),
        };
        let path = format!("{prefix}/Videos/probe/stream");
        let forwarded = &case["expected_forwarded_request"];
        let range = forwarded["headers"]["Range"].as_str().unwrap();
        let session = forwarded["query"]["PlaySessionId"]
            .as_str()
            .unwrap()
            .replace("{play_session_id}", "probe");
        let query = format!("PlaySessionId={session}");
        let mut uri = format!("{path}?{query}");
        let mut request = Request::get(&path)
            .extension(ConnectInfo(ConnInfo {
                peer: "127.0.0.1:12345".parse().unwrap(),
                local: None,
            }))
            .header("Range", range);
        let expected = &case["ordered_context_credentials"];
        // Reverse header insertion order and repeat each source with a discarded value.
        for credential in expected.as_array().unwrap().iter().rev() {
            let value = credential["value"].as_str().unwrap();
            match credential["in"].as_str().unwrap() {
                "query" => uri.push_str(&format!(
                    "&api_key={}&api_key=discard",
                    value.replace('<', "%3C").replace('>', "%3E")
                )),
                "header" => {
                    let name = credential["name"].as_str().unwrap();
                    request = request.header(name, value).header(name, "discard");
                }
                _ => panic!("unknown credential source: {id}"),
            }
        }
        let response = router
            .clone()
            .oneshot(request.uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            json!(response.status().as_u16()),
            case["expected_status"],
            "{id}"
        );
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.is_empty(), case["expected_status"] == 401, "{id}");
        let mut seen = recorder.0.lock().unwrap();
        assert_eq!(seen.len(), 1, "{id}");
        let observed = seen.pop().unwrap();
        assert_eq!(observed.path, path, "{id}");
        assert_eq!(observed.route, case["alias"], "{id}");
        assert_eq!(observed.query, query, "{id}");
        assert_eq!(
            observed.headers,
            vec![("range".to_owned(), range.to_owned())],
            "{id}"
        );
        assert_eq!(
            json!(observed.context),
            json!({"credential": expected[0], "credentials": expected}),
            "{id}"
        );
    }
}
