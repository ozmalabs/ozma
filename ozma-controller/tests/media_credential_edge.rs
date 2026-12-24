// SPDX-License-Identifier: AGPL-3.0-only
//! MEDIA-JF-STREAM-CRED: observe what reaches an ABI 1.6 worker after controller dispatch.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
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

fn credential_cases() -> Value {
    serde_json::from_str::<Value>(include_str!(
        "../../docs/media-migration/m0/fixtures/rust-wire-parity.json"
    ))
    .unwrap()["credential_context"]
        .take()
}

async fn probe_router(worker: Arc<dyn Capability>, dir: &std::path::Path) -> axum::Router {
    let (doc, verifier) = signed_probe(&credential_cases()["source_order"]);
    let mut config = HostConfig::new(ozma_controller::legacy::core_descriptor());
    // The controller descriptor currently offers 1.5. Opt in only on this isolated Host.
    config.core.contract.minor = 6;
    config.route_policy = RoutePolicy::from_value(&json!({
        "unauthenticated": {"probe": {}}, "credential_routes": {"probe": ["canonical", "emby"]}
    }))
    .unwrap();
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    let ticket = host.admit(&doc).unwrap();
    host.attach_in_process_at(&ticket, worker, 6);
    host.activate(&ticket).await.unwrap();
    assert_eq!(host.negotiated_minor("probe", ticket.generation), Some(6));
    controller(host, ticket.manifest.clone(), dir)
}

#[tokio::test]
async fn m0_stream_credentials_reach_worker_through_controller_router() {
    let cases = credential_cases();
    let recorder = Arc::new(Recorder::default());
    let dir = tempfile::tempdir().unwrap();
    let router = probe_router(recorder.clone(), dir.path()).await;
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

#[derive(serde::Deserialize)]
struct Reply {
    status: u16,
    headers: std::collections::BTreeMap<String, String>,
    body: Vec<u8>,
}

#[derive(serde::Deserialize)]
struct LiveCase {
    label: String,
    uri: String,
    headers: std::collections::BTreeMap<String, String>,
    status: u16,
    direct: Reply,
}

struct Python {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Python {
    fn start(dir: &std::path::Path) -> Self {
        let python = std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into());
        let mut child = Command::new(python)
            .args([
                "-IB",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/media_credential_edge.py"
                ),
            ])
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir)
            .env("TMPDIR", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Python from the Media Intent environment");
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, output }
    }

    fn read<T: serde::de::DeserializeOwned>(&mut self) -> T {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        // Never include a protocol line or deserializer diagnostics in panic output.
        serde_json::from_str(&line)
            .ok()
            .expect("Python compatibility probe failed")
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct CompatibilityWorker(Mutex<Python>);

#[async_trait]
impl Capability for CompatibilityWorker {
    async fn http(&self, request: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        let mut python = self.0.lock().unwrap();
        let input = python.child.stdin.as_mut().unwrap();
        let envelope = json!({"route": request.route, "path": request.path, "query": request.query,
                              "headers": request.headers, "context": request.context});
        writeln!(input, "{envelope}").unwrap();
        let reply: Reply = python.read();
        let mut response = HttpResponse::new(reply.status, reply.body);
        response.headers.extend(reply.headers);
        Ok(response)
    }
}

#[tokio::test]
#[ignore = "requires Media Intent Python dependencies"]
async fn live_jellyfin_stream_credentials_through_controller_edge() {
    let dir = tempfile::tempdir().unwrap();
    let python_dir = tempfile::tempdir().unwrap();
    let worker = Arc::new(CompatibilityWorker(Mutex::new(Python::start(
        python_dir.path(),
    ))));
    let router = probe_router(worker.clone(), dir.path()).await;
    let mut count = 0;
    loop {
        let case: Option<LiveCase> = worker.0.lock().unwrap().read();
        let Some(case) = case else { break };
        let label = case.label;
        assert_eq!(case.direct.status, case.status, "direct {label}");
        let mut request = Request::get(case.uri).extension(ConnectInfo(ConnInfo {
            peer: "127.0.0.1:12345".parse().unwrap(),
            local: None,
        }));
        for (name, value) in case.headers {
            request = request.header(name, value);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), case.direct.status, "{label}");
        for name in ["content-range", "accept-ranges", "content-length", "etag"] {
            let actual = response.headers().get(name).map(|h| h.to_str().unwrap());
            assert!(
                actual == case.direct.headers.get(name).map(String::as_str),
                "{label}: {name}"
            );
        }
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(body.as_ref() == case.direct.body, "{label}: body");
        match case.status {
            206 => {
                assert!(body.as_ref() == b"56789a", "{label}");
                assert!(
                    case.direct.headers["content-range"] == "bytes 5-10/16",
                    "{label}"
                );
            }
            200 => assert!(body.as_ref() == b"0123456789abcdef", "{label}"),
            416 => assert!(
                case.direct.headers["content-range"] == "bytes */16",
                "{label}"
            ),
            401 | 403 => (),
            _ => panic!("unexpected status for {label}"),
        }
        count += 1;
    }
    assert_eq!(count, 2 * 19);
    assert!(worker.0.lock().unwrap().child.wait().unwrap().success());
}
