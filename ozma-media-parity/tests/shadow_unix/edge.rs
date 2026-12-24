// SPDX-License-Identifier: AGPL-3.0-only
//! Drive the production split router without server startup or a legacy worker.
use super::*;
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::Request,
    Router,
};
use ozma_capability::edge::{Blocking, Edge};
use ozma_controller::{
    config::ErrorProfile,
    edge::{ConnInfo, ControllerEdge, CoreAuthEdge, SplitEdge},
    legacy,
    selection::{Gate, Implementation, RouteTable},
};
use ozma_controller_auth::{
    authn::{AuthConfig, CoreAuth, NodeTokens},
    edge::CoreEdge,
    legacy_policy,
    sessions::SessionStore,
    users::UserStore,
    CoreAuthenticator,
};
use ozma_controller_keystore::{revocation::RevocationList, JwtKeyRing, KeyPaths};
use tower::ServiceExt;

struct NoNodes;
impl NodeTokens for NoNodes {
    fn find_by_token(&self, _: &str) -> Option<String> {
        None
    }
}

fn router(process: &UnixShadowProcess) -> (Router, CoreAuth) {
    let dir = &process.workspace.path;
    let users = dir.join("users.json");
    fs::write(
        &users,
        json!({"users": [
            {"id":"fixture-user-1", "username":"first", "role":"owner"},
            {"id":"fixture-user-2", "username":"second", "role":"guest"}
        ]})
        .to_string(),
    )
    .unwrap();
    let keys = KeyPaths::in_dir(&dir.join("keys"));
    let auth = CoreAuth::new(
        AuthConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(UserStore::open(users)),
        Arc::new(JwtKeyRing::open(&keys).unwrap()),
        Arc::new(RevocationList::open(keys.jwt_revocations()).unwrap()),
        Arc::new(SessionStore::new(60)),
        Arc::new(NoNodes),
    );
    let authenticator = Arc::new(CoreAuthenticator(auth.clone()));
    let legacy = legacy::document(&legacy::launcher_digest())
        .unwrap()
        .manifest;
    let prepare = CoreEdge::new(
        auth.clone(),
        legacy_policy::routes(legacy::ROUTE_TIMEOUT_MS),
        legacy.routes.clone(),
    );
    let gate = Arc::new(Gate::default());
    gate.open(Implementation::RustProcess);
    let manifest = process
        .host()
        .serving_manifest(CAPABILITY_ID, process.generation)
        .unwrap();
    let edge = ControllerEdge {
        edge: Edge::new(process.host().clone(), authenticator.clone()),
        core_auth: CoreAuthEdge {
            prepare,
            local_login: None,
        },
        split: Some(SplitEdge {
            routes: Arc::new(RouteTable::new(vec![manifest], Arc::new(legacy))),
            gates: Arc::new([(CAPABILITY_ID.to_owned(), gate)].into()),
            auth: Arc::new(Blocking(authenticator)),
            profile: ErrorProfile::Legacy,
            cors: Default::default(),
        }),
    };
    (edge.router(), auth)
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> ShadowProjectedResponse {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .extension(ConnectInfo(ConnInfo {
            peer: "127.0.0.1:44000".parse().unwrap(),
            local: None,
        }))
        .header(
            "x-ozma-legacy-credential-authorization",
            "Bearer forged-carrier",
        )
        .header("cookie", "ozma_session=private-cookie");
    if let Some(jwt) = token {
        builder = builder.header("authorization", format!("Bearer {jwt}"));
    }
    let request = builder.body(Body::empty()).unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    for secret in ["forged-carrier", "private-cookie"]
        .into_iter()
        .chain(token)
    {
        for raw in parts
            .headers
            .values()
            .map(|v| v.as_bytes())
            .chain([bytes.as_ref()])
        {
            assert!(
                !raw.windows(secret.len()).any(|s| s == secret.as_bytes()),
                "credential echoed by edge"
            );
        }
    }
    ShadowProjectedResponse {
        status: parts.status.as_u16(),
        cache_control: parts
            .headers
            .get("cache-control")
            .map(|v| v.to_str().unwrap().to_owned()),
        body: strict_parse(std::str::from_utf8(&bytes).unwrap()).expect("JSON edge response"),
    }
}

fn check_dispatches(process: &UnixShadowProcess, count: usize) {
    assert!(
        fs::read(&process.work_log_path).unwrap() == b"dispatch\n".repeat(count),
        "unexpected worker dispatch count or non-marker log output (expected {count})"
    );
}

#[tokio::test]
async fn sqlite_continue_watching() {
    use ozma_media_parity::shadow::ShadowObservation;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut python = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python3".into()))
        .arg(harness_path("scripts/shadow_controller_capture.py"))
        .arg("--continue-index")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = python.stdin.take().unwrap();
    let mut lines = BufReader::new(python.stdout.take().unwrap()).lines();
    let (root, snapshot): (PathBuf, ShadowSnapshot) =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(snapshot.progress.is_empty());
    assert!(
        snapshot.delivery_offers.is_empty()
            && snapshot.offer_grants.is_empty()
            && snapshot.catalog_items.is_empty()
    );
    let process = UnixShadowProcess::spawn_with_index(
        &snapshot,
        signed_manifest_bytes(6).1,
        None,
        Some((&root, "progress.sqlite", "INDEX")),
    )
    .await;
    let (router, auth) = router(&process);
    let db = root.join("progress.sqlite");
    let contents = || {
        [
            fs::read(&db).unwrap(),
            fs::read(root.join("progress.sqlite-wal")).unwrap(),
        ]
    };
    let mut saved = None;
    for label in [
        "initial",
        "wrong-user",
        "save",
        "pending",
        "commit",
        "pending-revoke",
        "revoke",
        "renew",
        "stale",
        "corrupt-grant",
        "malformed",
    ] {
        let obs: ShadowObservation =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(obs.id, label);
        let req = &obs.request;
        let uri = format!("{}?{}", req.path, req.query);
        let token = auth.issue(&req.auth.as_ref().unwrap().principal_id, &[Scope::Read]);
        let before = contents();
        let actual = send(&router, "GET", &uri, Some(&token)).await;
        assert!(before == contents(), "worker changed index or WAL");
        assert_projected_matches_observed(&actual, &obs.response, label);
        match label {
            "wrong-user" => assert_eq!(actual.status, 403),
            "corrupt-grant" | "malformed" => assert_eq!(actual.status, 503),
            _ => {
                let items = actual.body["items"].as_array().unwrap();
                assert_eq!(items.len(), 20);
                let ids: Vec<_> = items
                    .iter()
                    .map(|i| i["provider_item_id"].as_str().unwrap())
                    .collect();
                match label {
                    "initial" => {
                        assert_eq!(&ids[..5], &["fx-b", "fx-c", "fx-a", "fx-a-cut", "tail-00"]);
                        assert_eq!(ids[19], "tail-15");
                        assert_eq!(items[2]["position_ms"], 30000);
                        let moved = root.join("offline");
                        fs::rename(&db, &moved).unwrap();
                        let failed = send(&router, "GET", &uri, Some(&token)).await;
                        assert_eq!(failed.status, 503);
                        assert_eq!(
                            failed.body,
                            json!({"detail":"Continue watching is unavailable"})
                        );
                        assert!(!db.exists());
                        fs::rename(moved, &db).unwrap();
                    }
                    "save" => {
                        assert_eq!(ids[0], "fx-a");
                        assert_eq!(items[0]["position_ms"], 6000);
                        saved = Some(actual.body);
                    }
                    "pending" => assert_eq!(actual.body, saved.take().unwrap()),
                    "revoke" => assert!(!ids.contains(&"fx-b")),
                    "stale" => assert!(!ids.contains(&"fx-c")),
                    "commit" | "pending-revoke" | "renew" => {
                        assert_eq!(&ids[..3], &["fx-b", "fx-c", "tail-00"]);
                        assert_eq!(ids[19], "tail-17");
                    }
                    _ => unreachable!(),
                }
            }
        }
        input.write_all(b"done\n").await.unwrap();
    }
    check_dispatches(&process, 12);
    drop((router, auth));
    process.assert_files_unchanged();
    process.graceful_shutdown().await;
    drop(input);
    assert!(python.wait().await.unwrap().success());
    assert!(!root.exists());
}

#[tokio::test]
async fn sqlite_local_library() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut python = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python3".into()))
        .arg(harness_path("scripts/shadow_controller_capture.py"))
        .arg("--local-index")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = python.stdin.take().unwrap();
    let mut lines = BufReader::new(python.stdout.take().unwrap()).lines();
    let (root, snapshot): (PathBuf, ShadowSnapshot) =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(
        snapshot.catalog_items.is_empty()
            && snapshot.delivery_offers.is_empty()
            && snapshot.offer_grants.is_empty()
            && snapshot.progress.is_empty()
            && snapshot.playback_sessions.is_empty()
            && snapshot.now_ms == 0
    );
    let process = UnixShadowProcess::spawn_with_index(
        &snapshot,
        signed_manifest_bytes(6).1,
        None,
        Some((&root, "playback.sqlite", "PLAYBACK")),
    )
    .await;
    let (router, auth) = router(&process);
    let contents = || {
        [
            "progress.sqlite",
            "progress.sqlite-wal",
            "playback.sqlite",
            "playback.sqlite-wal",
        ]
        .map(|file| fs::read(root.join(file)).unwrap())
    };
    let browse = "/api/v1/media/catalog/browse";
    let write = auth.issue("fixture-user-1", &[Scope::Write]);
    let admin = auth.issue("fixture-user-1", &[Scope::Admin]);
    assert_eq!(send(&router, "GET", browse, None).await.status, 401);
    assert_eq!(send(&router, "GET", browse, Some(&write)).await.status, 403);
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        assert_eq!(
            send(&router, method, browse, Some(&admin)).await.status,
            405
        );
    }
    let long = format!("{browse}?cursor={}", "x".repeat(8193));
    assert_eq!(send(&router, "GET", &long, Some(&admin)).await.status, 414);
    check_dispatches(&process, 0);
    let unsupported = [
        "cursor=bad&mode=search",
        "provider=other",
        "media_type=series",
        "grant=fake",
    ];
    for query in unsupported {
        let before = contents();
        let actual = send(&router, "GET", &format!("{browse}?{query}"), Some(&admin)).await;
        assert_eq!(actual.status, 422, "{query}");
        let detail = "Unsupported shadow catalog query";
        assert_eq!(actual.body, json!({"detail":detail}));
        assert!(before == contents());
    }
    let cases = [
        ("browse", 200),
        ("browse-other", 403),
        ("browse-local", 200),
        ("browse-remote", 200),
        ("browse-limit", 422),
        ("browse-int", 422),
        ("browse-bool", 422),
        ("page-first", 200),
        ("page-python", 200),
        ("page-rust", 200),
        ("page-denied", 403),
        ("page-scope", 400),
        ("page-limit", 400),
        ("page-provider", 400),
        ("page-media_type", 400),
        ("page-include_stale", 400),
        ("page-empty", 400),
        ("page-malformed", 400),
        ("page-signature", 400),
        ("page-json", 400),
        ("mixed", 200),
        ("native", 200),
        ("local", 200),
        ("remote", 200),
        ("wrong-continue-watching", 403),
        ("wrong-progress", 403),
        ("wrong-playback", 403),
        ("revoked-list", 200),
        ("browse-revoked", 200),
        ("revoked", 404),
        ("retained", 200),
        ("old-source", 409),
        ("new-source", 200),
        ("rescanned", 200),
        ("same-asset", 200),
        ("browse-rescan", 200),
        ("page-rescan", 409),
        ("page-before-sync", 200),
        ("page-changed", 409),
        ("page-with-stale", 200),
        ("page-stale-end", 200),
        ("browse-fresh", 200),
        ("browse-empty", 200),
        ("browse-stale", 200),
        ("override-browse", 503),
        ("digest", 503),
        ("digest-list", 503),
        ("path", 503),
        ("path-list", 503),
        ("identity", 503),
        ("identity-list", 503),
        ("kind", 503),
        ("kind-list", 503),
        ("tie-a", 200),
        ("tie-b", 200),
        ("tie-local", 200),
        ("tie-filter", 200),
        ("tie-end", 200),
        ("wrong-root", 503),
        ("wrong-root-list", 503),
        ("wrong-root-browse", 503),
        ("bad-key-browse", 503),
    ];
    for (expected, status) in cases {
        let (label, uri, user): (String, String, String) =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(label, expected);
        let jwt = auth.issue(&user, &[Scope::Read]);
        let before = contents();
        let actual = send(&router, "GET", &uri, Some(&jwt)).await;
        assert!(before == contents(), "worker wrote to storage: {label}");
        assert_eq!(actual.status, status, "{label}: {}", actual.body);
        let ack = match actual.body["next_cursor"].as_str() {
            Some(cursor) => format!("read {cursor}\n"),
            None => "read\n".to_owned(),
        };
        input.write_all(ack.as_bytes()).await.unwrap();
        if status == 503 {
            let detail = if label.ends_with("-browse") {
                "Media catalog is unavailable"
            } else if label.ends_with("-list") {
                "Continue watching is unavailable"
            } else {
                "Media playback authorization is unavailable"
            };
            assert_eq!(actual.body, json!({"detail": detail}));
            continue;
        }
        let observed: ShadowObservedResponse =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_projected_matches_observed(&actual, &observed, &label);
        match expected {
            "browse" | "browse-revoked" | "browse-rescan" | "browse-stale" => {
                let items = actual.body["items"].as_array().unwrap();
                assert_eq!(items.len(), 2);
                assert!(items
                    .iter()
                    .all(|i| i["principal_scope"] == snapshot.viewer.principal_scope));
                assert!(!actual.body.to_string().contains("Other viewer"));
            }
            "browse-empty" => assert_eq!(actual.body["items"], json!([])),
            "tie-a" | "tie-filter" => {
                assert_eq!(actual.body["items"][0]["provider_item_id"], "tie-a")
            }
            "tie-b" | "tie-end" => assert_eq!(actual.body["items"][0]["provider_item_id"], "tie-b"),
            "tie-local" => assert_eq!(actual.body["items"][0]["provider"], "ozma-local"),
            "page-stale-end" => assert_eq!(actual.body["items"][0]["freshness"], "stale"),
            "mixed" | "rescanned" => {
                assert_eq!(actual.body["items"][0]["provider"], "ozma-local");
                assert_eq!(actual.body["items"][1]["provider"], "jellyfin");
            }
            "revoked-list" => {
                assert_eq!(actual.body["items"].as_array().unwrap().len(), 1);
                assert_eq!(actual.body["items"][0]["provider"], "jellyfin");
            }
            "native" | "retained" | "same-asset" => {
                assert_eq!(actual.body["progress"]["position_ms"], 1234);
                assert!(actual.body["provider_progress"].is_null());
            }
            _ => {}
        }
    }
    check_dispatches(&process, cases.len() + unsupported.len());
    drop((router, auth));
    process.assert_files_unchanged();
    process.graceful_shutdown().await;
    input.write_all(b"done\n").await.unwrap();
    drop(input);
    assert!(python.wait().await.unwrap().success());
    assert!(!root.exists());
}

#[tokio::test]
async fn sqlite_playback_registry() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut python = Command::new(std::env::var("PYTHON").unwrap_or_else(|_| "python3".into()))
        .arg(harness_path("scripts/shadow_controller_capture.py"))
        .arg("--playback-registry")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = python.stdin.take().unwrap();
    let mut lines = BufReader::new(python.stdout.take().unwrap()).lines();
    let (root, snapshot): (PathBuf, ShadowSnapshot) =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert!(snapshot.playback_sessions.is_empty());
    assert!(
        snapshot.delivery_offers.is_empty()
            && snapshot.offer_grants.is_empty()
            && snapshot.catalog_items.is_empty()
    );
    let process = UnixShadowProcess::spawn_with_index(
        &snapshot,
        signed_manifest_bytes(6).1,
        None,
        Some((&root, "playback.sqlite", "PLAYBACK")),
    )
    .await;
    let (router, auth) = router(&process);
    let db = root.join("playback.sqlite");
    let contents = || {
        [
            fs::read(&db).unwrap(),
            fs::read(root.join("playback.sqlite-wal")).unwrap(),
        ]
    };
    let mut opening = None;
    let cases = [
        ("expiry", 409),
        ("heartbeat", 200),
        ("wrong-user", 403),
        ("other-scope", 404),
        ("other-user", 404),
        ("grant", 409),
        ("revision", 409),
        ("closed", 200),
        ("replaced", 409),
        ("opening", 200),
        ("permission", 404),
        ("corrupt-grant", 503),
        ("expired-grant", 404),
        ("stale-catalog", 404),
        ("corrupt-offer", 503),
        ("aged-evidence", 404),
        ("revoked", 404),
        ("grant-replaced", 409),
        ("stale-revision", 404),
        ("offer-replaced", 409),
        ("race", 403),
        ("pending", 200),
        ("committed", 200),
        ("bad-state", 503),
        ("bad-binding", 503),
    ];
    for (expected, status) in cases {
        let (label, id, user): (String, String, String) =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(label, expected);
        let jwt = auth.issue(&user, &[Scope::Read]);
        let uri = format!("/api/v1/media/playback?session_id={id}&principal_user_id=fixture-user-1&principal_scope=viewer%3Afixture-user-1&db_path=other.sqlite");
        let before = contents();
        let media = root.join("progress.sqlite");
        let index_bytes = || {
            [
                fs::read(&media).unwrap(),
                fs::read(root.join("progress.sqlite-wal")).unwrap(),
            ]
        };
        let initial = index_bytes();
        let actual = send(&router, "GET", &uri, Some(&jwt)).await;
        assert!(before == contents(), "worker changed registry or WAL");
        assert_eq!(initial != index_bytes(), label == "race", "{label}");
        if label == "heartbeat" {
            let moved = root.join("offline");
            fs::rename(&db, &moved).unwrap();
            let failed = send(&router, "GET", &uri, Some(&jwt)).await;
            assert_eq!(failed.status, 503);
            assert_eq!(
                failed.body,
                json!({"detail":"Playback owner session is unavailable"})
            );
            assert!(!db.exists());
            fs::rename(moved, &db).unwrap();
            let offline = root.join("media-offline");
            fs::rename(&media, &offline).unwrap();
            fs::copy(&offline, &media).unwrap();
            let failed = send(&router, "GET", &uri, Some(&jwt)).await;
            assert_eq!(failed.status, 503);
            assert_eq!(
                failed.body,
                json!({"detail":"Media playback authorization is unavailable"})
            );
            fs::rename(offline, &media).unwrap();
        }
        input.write_all(b"read\n").await.unwrap();
        // Python GET needs BEGIN IMMEDIATE; compare the pending read to the
        // preceding GET at the same committed version while the writer holds it.
        let observed: ShadowObservedResponse = if label == "pending" {
            opening.take().unwrap()
        } else {
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
        };
        assert_eq!(observed.status, status, "{label}");
        assert_projected_matches_observed(&actual, &observed, &label);
        if label == "opening" {
            opening = Some(observed);
        }
    }
    check_dispatches(&process, cases.len() + 2);
    drop((router, auth));
    process.assert_files_unchanged();
    process.graceful_shutdown().await;
    input.write_all(b"done\n").await.unwrap();
    drop(input);
    assert!(python.wait().await.unwrap().success());
    assert!(!root.exists());
}

#[tokio::test]
async fn controller_edge_jwt_reads_mutations_and_disconnect() {
    let fixture = load_fixture();
    let (_, key) = signed_manifest_bytes(6);
    let mut total = 0;
    for scenario in &fixture.scenarios {
        let mut process = UnixShadowProcess::spawn(&scenario.snapshot, key.clone(), None).await;
        let (router, auth) = router(&process);
        let mut dispatched = 0;
        for obs in &scenario.observations {
            let req = &obs.request;
            let jwt = req
                .auth
                .as_ref()
                .map(|a| auth.issue(&a.principal_id, &authenticated(a).scopes));
            total += 1;
            let uri = if req.query.is_empty() {
                req.path.clone()
            } else {
                format!("{}?{}", req.path, req.query)
            };
            let actual = send(&router, "GET", &uri, jwt.as_deref()).await;
            assert_projected_matches_observed(&actual, &obs.response, &obs.id);
            // Wrong-viewer denials belong to the worker; scope and missing-token denials to the edge.
            if req.auth.as_ref().is_some_and(|a| a.scopes != ["write"]) {
                dispatched += 1;
            }
            check_dispatches(&process, dispatched);
        }

        if scenario.id != active_scenario(&fixture).id {
            drop((router, auth));
            process.assert_files_unchanged();
            process.graceful_shutdown().await;
            continue;
        }
        let admin = auth.issue("fixture-user-1", &[Scope::Admin]);
        let cases = mutation_routes();
        assert_eq!(cases.len(), 25);
        for case in cases {
            let method = case["method"].as_str().unwrap();
            let path = case["path"].as_str().unwrap();
            let refused = send(&router, method, path, Some(&admin)).await;
            assert_eq!(
                refused.status,
                case["expected_status"].as_u64().unwrap() as u16,
                "{method} {path}"
            );
        }
        check_dispatches(&process, dispatched);
        let paths = [
            "/api/v1/media/catalog/browse",
            "/api/v1/media/continue-watching",
            "/api/v1/media/playback?session_id=session-active-1",
            "/api/v1/media/progress?work_id=x&edition_id=y",
        ];
        let revoked = auth.issue("fixture-user-1", &[Scope::Read]);
        // Even a populated JSON snapshot cannot stand in for the pinned catalog.
        let unavailable = send(&router, "GET", "/api/v1/media/catalog/browse", Some(&admin)).await;
        assert_eq!(unavailable.status, 503);
        assert_eq!(
            unavailable.body,
            json!({"detail":"Media catalog is unavailable"})
        );
        dispatched += 1;
        auth.revoke_token(&revoked).unwrap();
        for path in paths {
            for invalid in ["invalid-bearer", &revoked] {
                assert_eq!(send(&router, "GET", path, Some(invalid)).await.status, 401);
            }
        }
        check_dispatches(&process, dispatched);
        let mut closed = process
            .host()
            .connection_closed(CAPABILITY_ID, process.generation)
            .unwrap();
        process.child.as_mut().unwrap().start_kill().unwrap();
        assert!(!process.wait_child(Duration::from_secs(5)).await.success());
        tokio::time::timeout(Duration::from_secs(5), closed.wait_for(|v| *v))
            .await
            .unwrap()
            .unwrap();
        for path in paths {
            assert_eq!(send(&router, "GET", path, Some(&admin)).await.status, 503);
            assert_eq!(send(&router, "GET", path, None).await.status, 401);
        }
        check_dispatches(&process, dispatched);
        drop((router, auth));
        process.finish_after_worker_exit().await;
    }
    assert_eq!(total, 52);
}
