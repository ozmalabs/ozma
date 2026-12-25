// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test-only dispatch of the progress POST corpus.
#[cfg(target_os = "linux")]
mod unix;
use super::{capture_fixture, progress_rows, seeded, Fixture, Scratch, ShadowAuthDescriptor};
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::Request,
    Router,
};
use ozma_capability::{
    capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse},
    edge::Edge,
    host::{Host, HostConfig, NoCoreService},
    manifest::{Manifest, ManifestDocument, Method},
    scopes::Scope,
    signing::{sign_with_seed, ManifestKey, ManifestVerifier},
};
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
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const PATH: &str = "/api/v1/media/progress";
const ROUTE: &str = "media.progress.write";
const PROGRESS_READ: &str = "media.progress.read";
const BROWSE: &str = "/api/v1/media/catalog/browse";
const BROWSE_READ: &str = "media.catalog.browse.read";
const CONTINUE: &str = "/api/v1/media/continue-watching";
const CONTINUE_READ: &str = "media.shadow.continue-watching";
const OPEN: &str = "/api/v1/media/playback/open";
const EVENT: &str = "/api/v1/media/playback/event";
const READ: &str = "/api/v1/media/playback";
const HLS: &str = "/api/v1/media/hls/";
const HLS_ROUTE: &str = "media.hls.session_id.asset_path.read";
const HLS_POST: &str = "media.offers.offer_id.hls.write";
const TRACKS: &str = "media.offers.offer_id.tracks.read";
const SEARCH: &str = "media.catalog.search.read";
const ITEM: &str = "media.catalog.items.provider.provider_item_id.read";
const SELECT: &str = "media.offers.select.read";
const COLLECTIONS: &str = "media.catalog.collections.read";
const MEMBERS: &str = "media.catalog.collections.collection_id.members.read";
const LIBRARY: &str = "media.catalog.library-access.read";
const CANDIDATES: &str = "media.catalog.identity-candidates.media_type.namespace..374c08b5";
const IDENTITY: &str = "media.catalog.items.provider.provider_item_id.identity.write";
const METADATA: &str = "media.catalog.items.provider.provider_item_id.metadata.write";
const WATCHLIST: &str = "/api/v1/media/watchlist";
const WATCH_READ: &str = "media.watchlist.read";
const WATCH_WRITE: &str = "media.watchlist.write";
const MOVIES: &str = "/api/v1/media/movie-watches";
const CANCEL_MOVIE: &str = "/api/v1/media/movie-watches/{watch_id}/cancel";
const MOVIE_READ: &str = "media.movie-watches.read";
const MOVIE_CANCEL: &str = "media.movie-watches.watch_id.cancel.write";
const WF_LIST: &str = "media.workflows.jobs.read";
const WF_GET: &str = "media.workflows.jobs.job_id.read";
const WF_SUBMIT: &str = "media.workflows.jobs.write";
const WF_CANCEL: &str = "media.workflows.jobs.job_id.cancel.write";
const WF_RECONSIDER: &str = "media.workflows.jobs.job_id.reconsider.write";
const WF_RESUME: &str = "media.workflows.jobs.job_id.resume.write";
const WF_DISPATCH: &str = "media.workflows.jobs.job_id.dispatch.write";
const PLACE_LIST: &str = "media.placement-policies.read";
const PLACE_PUT: &str = "media.placement-policies.policy_id.write";
const OPT_LIST: &str = "media.optimization-policies.read";
const OPT_PUT: &str = "media.optimization-policies.policy_id.write";
const PLACE_JOBS: &str = "media.placement-jobs.read";
const PLACE_CANCEL: &str = "media.placement-jobs.job_id.cancel.write";
const ACQUISITIONS: &str = "media.acquisitions.read";
const ARTWORK: &str = "media.catalog.artwork.entity_type.entity_id.image_type..1cf2107a";
const SEERR: &str = "media.discovery.seerr.read";
const HEALTH: &str = "media.health.admin";
const ROUTER_SEARCH: &str = "media.search.read";
const CONTROL: &str = "media.control.write";
const PLAY: &str = "media.play.write";
const OFFER_PLAY: &str = "media.offers.offer_id.play.write";
const JOB_GET: &str = "media.hls-jobs.job_id.read";
const JOB_CANCEL: &str = "media.hls-jobs.job_id.write";
const HLS_CLOSE: &str = "media.hls.session_id.write";
const CONTENT_ROUTE: &str = "media.offers.offer_id.content.read";
const ISSUE_ROUTE: &str = "media.offers.offer_id.content-ticket.read";
const INFO: [&str; 2] = [
    "items.item_id.playbackinfo.public",
    "emby.items.item_id.playbackinfo.public",
];
const LOGOUT: [&str; 2] = ["sessions.logout.public", "emby.sessions.logout.public"];
const PLAYING: [[&str; 2]; 3] = [
    ["sessions.playing.public", "emby.sessions.playing.public"],
    [
        "sessions.playing.progress.public",
        "emby.sessions.playing.progress.public",
    ],
    [
        "sessions.playing.stopped.public",
        "emby.sessions.playing.stopped.public",
    ],
];
const SERVER_PUBLIC: [&str; 9] = [
    "system.info.public.public",
    "emby.system.info.public.public",
    "branding.configuration.public",
    "emby.branding.configuration.public",
    "quickconnect.enabled.public",
    "emby.quickconnect.enabled.public",
    "users.public.public.e5ef06",
    "users.public.public.c18365",
    "emby.users.public.public",
];
const LOGIN: [&str; 4] = [
    "users.authenticatebyname.public.b5213d",
    "users.authenticatebyname.public.b3d2ad",
    "emby.users.authenticatebyname.public.ffde80",
    "emby.users.authenticatebyname.public.f2d44d",
];
const SERVER_PRIVATE: [&str; 8] = [
    "system.info.public",
    "emby.system.info.public",
    "system.endpoint.public",
    "emby.system.endpoint.public",
    "users.me.public",
    "emby.users.me.public",
    "users.user_id.public",
    "emby.users.user_id.public",
];
const CAPABILITIES: [&str; 2] = [
    "sessions.capabilities.full.public",
    "emby.sessions.capabilities.full.public",
];
const JF_HLS: [&str; 2] = [
    "videos.item_id.hls.play_session_id.hls_session_id.asset.7c5c61c9",
    "emby.videos.item_id.hls.play_session_id.hls_session_id..6c5a2ffc",
];
const JF_LIBRARY: [&str; 50] = [
    "items.item_id.images.image_type.public",
    "emby.items.item_id.images.image_type.public",
    "items.item_id.images.image_type.image_index.public",
    "emby.items.item_id.images.image_type.image_index.public",
    "displaypreferences.preference_id.public",
    "emby.displaypreferences.preference_id.public",
    "items.item_id.ancestors.public",
    "emby.items.item_id.ancestors.public",
    "items.item_id.collections.public",
    "emby.items.item_id.collections.public",
    "items.item_id.similar.public",
    "emby.items.item_id.similar.public",
    "items.item_id.thememedia.public",
    "emby.items.item_id.thememedia.public",
    "playback.bitratetest.public",
    "emby.playback.bitratetest.public",
    "sessions.public",
    "emby.sessions.public",
    "shows.nextup.public",
    "emby.shows.nextup.public",
    "studios.public",
    "emby.studios.public",
    "syncplay.list.public",
    "emby.syncplay.list.public",
    "users.user_id.items.item_id.intros.public",
    "emby.users.user_id.items.item_id.intros.public",
    "userviews.public",
    "emby.userviews.public",
    "users.user_id.views.public",
    "emby.users.user_id.views.public",
    "items.public",
    "emby.items.public",
    "users.user_id.items.public",
    "emby.users.user_id.items.public",
    "items.latest.public",
    "emby.items.latest.public",
    "items.filters.public",
    "emby.items.filters.public",
    "items.filters2.public",
    "emby.items.filters2.public",
    "useritems.resume.public",
    "emby.useritems.resume.public",
    "items.item_id.public",
    "emby.items.item_id.public",
    "users.user_id.items.item_id.public",
    "emby.users.user_id.items.item_id.public",
    "useritems.item_id.userdata.public",
    "emby.useritems.item_id.userdata.public",
    "users.user_id.items.item_id.userdata.public",
    "emby.users.user_id.items.item_id.userdata.public",
];
fn jellyfin_writes() -> impl Iterator<Item = &'static str> {
    INFO.into_iter()
        .chain(LOGOUT)
        .chain(PLAYING.into_iter().flatten())
}
fn jellyfin_routes() -> Vec<&'static str> {
    DIRECT
        .into_iter()
        .chain(jellyfin_writes())
        .chain(SERVER_PRIVATE)
        .chain(JF_LIBRARY)
        .chain(JF_HLS)
        .chain(CAPABILITIES)
        .collect()
}
const DIRECT: [&str; 2] = [
    "videos.item_id.stream.public",
    "emby.videos.item_id.stream.public",
];

struct Progress {
    db: Arc<Scratch>,
    // One clock value per request. Consumption also witnesses dispatch.
    now: Mutex<Option<String>>,
}

#[async_trait]
impl Capability for Progress {
    async fn http(&self, request: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        let now = self
            .now
            .lock()
            .unwrap()
            .take()
            .expect("unexpected dispatch");
        Ok(write(&self.db, request, &now, || true).await)
    }
}

fn authenticated(request: &HttpRequest) -> ShadowAuthDescriptor {
    assert_eq!(
        request.method,
        if matches!(request.route.as_str(), JOB_CANCEL | HLS_CLOSE)
            || (request.route == WATCH_WRITE && request.method == Method::Delete)
        {
            Method::Delete
        } else if matches!(
            request.route.as_str(),
            IDENTITY | METADATA | PLACE_PUT | OPT_PUT
        ) {
            Method::Put
        } else if request.route == CONTENT_ROUTE && request.method == Method::Head {
            Method::Head
        } else if request.path == READ
            || matches!(
                request.route.as_str(),
                HLS_ROUTE
                    | JOB_GET
                    | PROGRESS_READ
                    | CONTINUE_READ
                    | BROWSE_READ
                    | CONTENT_ROUTE
                    | TRACKS
                    | SEARCH
                    | ITEM
                    | SELECT
                    | COLLECTIONS
                    | MEMBERS
                    | LIBRARY
                    | CANDIDATES
                    | WATCH_READ
                    | MOVIE_READ
                    | WF_LIST
                    | WF_GET
                    | PLACE_LIST
                    | ACQUISITIONS
                    | ARTWORK
                    | SEERR
                    | HEALTH
                    | ROUTER_SEARCH
                    | OPT_LIST
                    | PLACE_JOBS
            )
        {
            Method::Get
        } else {
            Method::Post
        }
    );
    assert!(request.header("authorization").is_none());
    assert!(request
        .header("x-ozma-legacy-credential-authorization")
        .is_none());
    let ctx = &request.context;
    assert!(ctx.credential.is_none() && ctx.credentials.is_none());
    let principal = ctx.principal.as_ref().expect("authenticated route");
    serde_json::from_value(json!({
        "principal_kind": principal.kind, "principal_id": principal.id,
        "auth_method": ctx.auth_method, "scopes": ctx.scopes,
    }))
    .unwrap()
}

async fn write(
    scratch: &Scratch,
    request: HttpRequest,
    now: &str,
    current: impl FnOnce() -> bool,
) -> HttpResponse {
    assert_eq!(request.route, ROUTE);
    assert_eq!(request.path, PATH);
    let auth = authenticated(&request);
    let bytes = request.body.bytes().await.unwrap();
    let mut db = scratch.open();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    let result = super::guarded_post(
        &mut db,
        Some(&auth),
        std::str::from_utf8(&bytes).unwrap(),
        now,
        current,
    );
    HttpResponse::json(result.status, &result.body)
}

struct NoNodes;
impl NodeTokens for NoNodes {
    fn find_by_token(&self, _: &str) -> Option<String> {
        None
    }
}

fn signed(process: bool) -> (ManifestDocument, ManifestVerifier) {
    signed_as(process, "probe")
}

fn signed_as(process: bool, capability: &str) -> (ManifestDocument, ManifestVerifier) {
    let (implementation, resources) = if process {
        (
            "rust-process",
            json!(unix::STORES.map(|(id, name, _)| json!({"id":id, "kind":"storage", "name":name, "use":"exclusive", "access":"read-write"}))),
        )
    } else {
        ("rust-inproc", json!([]))
    };
    let media: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../capabilities/media/manifest.json"
    )))
    .unwrap();
    let route = media["manifest"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == ROUTE)
        .unwrap();
    assert_eq!(route["scope"], "write");
    let mut routes = vec![route.clone()];
    if process {
        for (id, path) in [(PROGRESS_READ, PATH), (BROWSE_READ, BROWSE)] {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(route["path"], path);
            assert_eq!(route["methods"], json!(["GET"]));
            assert_eq!(route["scope"], "read");
            routes.push(route.clone());
        }
        routes.push(json!({"id":CONTINUE_READ,"path":CONTINUE,"methods":["GET"],"scope":"read","kind":"http"}));
        for id in SERVER_PUBLIC
            .into_iter()
            .chain(LOGIN)
            .chain(jellyfin_routes())
        {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(route["auth"], "none");
            if SERVER_PUBLIC.contains(&id) || LOGIN.contains(&id) {
                assert!(route.get("credential").is_none());
                assert_eq!(
                    route["methods"],
                    json!([if LOGIN.contains(&id) { "POST" } else { "GET" }])
                );
                routes.push(route.clone());
                continue;
            }
            if SERVER_PRIVATE.contains(&id)
                || JF_LIBRARY.contains(&id)
                || CAPABILITIES.contains(&id)
            {
                assert_eq!(
                    route["methods"],
                    json!([if CAPABILITIES.contains(&id) {
                        "POST"
                    } else {
                        "GET"
                    }])
                );
                assert_eq!(route["credential"]["kind"], "jellyfin_token");
            }
            let mut sources = vec![
                json!({"in":"header","name":"x-emby-token"}),
                json!({"in":"header","name":"authorization"}),
            ];
            if JF_HLS.contains(&id) {
                assert_eq!(route["methods"], json!(["GET"]));
                assert_eq!(route["credential"]["kind"], "jellyfin_stream");
                assert_eq!(route["timeout_ms"], 300000);
                sources.clear();
            }
            if DIRECT.contains(&id) || JF_HLS.contains(&id) {
                sources.insert(0, json!({"in":"query","name":"api_key"}));
            }
            assert_eq!(route["credential"]["sources"], json!(sources));
            routes.push(route.clone());
        }
        let hls = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == HLS_ROUTE)
            .unwrap();
        assert_eq!(hls["methods"], json!(["GET"]));
        assert_eq!(hls["scope"], "read");
        routes.push(hls.clone());
        let tracks = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == TRACKS)
            .unwrap();
        assert_eq!(tracks["path"], "/api/v1/media/offers/{offer_id}/tracks");
        assert_eq!(tracks["methods"], json!(["GET"]));
        assert_eq!(tracks["scope"], "read");
        routes.push(tracks.clone());
        for (id, path) in [
            (SEARCH, "/api/v1/media/catalog/search"),
            (
                IDENTITY,
                "/api/v1/media/catalog/items/{provider}/{provider_item_id}/identity",
            ),
            (
                METADATA,
                "/api/v1/media/catalog/items/{provider}/{provider_item_id}/metadata",
            ),
            (
                ITEM,
                "/api/v1/media/catalog/items/{provider}/{provider_item_id}",
            ),
            (SELECT, "/api/v1/media/offers/select"),
            (COLLECTIONS, "/api/v1/media/catalog/collections"),
            (
                MEMBERS,
                "/api/v1/media/catalog/collections/{collection_id}/members",
            ),
            (LIBRARY, "/api/v1/media/catalog/library-access"),
            (
                CANDIDATES,
                "/api/v1/media/catalog/identity-candidates/{media_type}/{namespace}/{external_id}",
            ),
        ] {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(route["path"], path);
            let put = matches!(id, IDENTITY | METADATA);
            assert_eq!(route["methods"], json!([if put { "PUT" } else { "GET" }]));
            assert_eq!(route["scope"], if put { "write" } else { "read" });
            routes.push(route.clone());
        }
        let content = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == CONTENT_ROUTE)
            .unwrap();
        assert_eq!(content["path"], "/api/v1/media/offers/{offer_id}/content");
        assert_eq!(content["methods"], json!(["GET", "HEAD"]));
        assert_eq!(content["scope"], "read");
        routes.push(content.clone());
        if capability == "media" {
            let issue = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == ISSUE_ROUTE)
                .unwrap();
            assert_eq!(
                issue["path"],
                "/api/v1/media/offers/{offer_id}/content-ticket"
            );
            assert_eq!(issue["methods"], json!(["POST"]));
            assert_eq!(issue["scope"], "read");
            routes.push(issue.clone());
        }
        let hls_post = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == HLS_POST)
            .unwrap();
        assert_eq!(hls_post["path"], "/api/v1/media/offers/{offer_id}/hls");
        assert_eq!(hls_post["methods"], json!(["POST"]));
        assert_eq!(hls_post["scope"], "write");
        routes.push(hls_post.clone());
        let close = media["manifest"]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == HLS_CLOSE)
            .unwrap();
        assert_eq!(close["methods"], json!(["DELETE"]));
        assert_eq!(close["scope"], "write");
        routes.push(close.clone());
        for (id, path, method) in [
            (PLACE_LIST, "placement-policies", "GET"),
            (PLACE_PUT, "placement-policies/{policy_id}", "PUT"),
            (OPT_LIST, "optimization-policies", "GET"),
            (OPT_PUT, "optimization-policies/{policy_id}", "PUT"),
            (PLACE_JOBS, "placement-jobs", "GET"),
            (PLACE_CANCEL, "placement-jobs/{job_id}/cancel", "POST"),
            (ACQUISITIONS, "acquisitions", "GET"),
            (
                ARTWORK,
                "catalog/artwork/{entity_type}/{entity_id}/{image_type}/{image_index}",
                "GET",
            ),
            (SEERR, "discovery/seerr", "GET"),
            (HEALTH, "health", "GET"),
            (ROUTER_SEARCH, "search", "GET"),
            (CONTROL, "control", "POST"),
            (PLAY, "play", "POST"),
            (OFFER_PLAY, "offers/{offer_id}/play", "POST"),
        ] {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(route["path"], format!("/api/v1/media/{path}"));
            assert_eq!(route["methods"], json!([method]));
            assert_eq!(
                route["scope"],
                if id == HEALTH {
                    "admin"
                } else if method == "GET" {
                    "read"
                } else {
                    "write"
                }
            );
            routes.push(route.clone());
        }
        for (id, suffix) in [
            (WF_LIST, ""),
            (WF_GET, "/{job_id}"),
            (WF_SUBMIT, ""),
            (WF_CANCEL, "/{job_id}/cancel"),
            (WF_RECONSIDER, "/{job_id}/reconsider"),
            (WF_RESUME, "/{job_id}/resume"),
            (WF_DISPATCH, "/{job_id}/dispatch"),
        ] {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            let read = matches!(id, WF_LIST | WF_GET);
            assert_eq!(
                route["path"],
                format!("/api/v1/media/workflows/jobs{suffix}")
            );
            assert_eq!(route["methods"], json!([if read { "GET" } else { "POST" }]));
            assert_eq!(route["scope"], if read { "read" } else { "write" });
            routes.push(route.clone());
        }
        for (id, methods, scope) in [
            (WATCH_READ, json!(["GET"]), "read"),
            (WATCH_WRITE, json!(["POST", "DELETE"]), "write"),
        ] {
            let route = media["manifest"]["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap();
            assert_eq!(route["path"], WATCHLIST);
            assert_eq!(route["methods"], methods);
            assert_eq!(route["scope"], scope);
            routes.push(route.clone());
        }
        for (id, path, method, scope) in [
            (MOVIE_READ, MOVIES, "GET", "read"),
            (MOVIE_CANCEL, CANCEL_MOVIE, "POST", "write"),
        ] {
            routes
                .push(json!({"id":id,"path":path,"methods":[method],"scope":scope,"kind":"http"}));
        }
        // Python exposes status GET. Job DELETE is a fixture-only extension.
        for (id, method, scope) in [(JOB_GET, "GET", "read"), (JOB_CANCEL, "DELETE", "write")] {
            routes.push(json!({"id":id,"path":"/api/v1/media/hls-jobs/{job_id}","methods":[method],"scope":scope,"kind":"http"}));
        }
        routes.push(json!({"id":"media.playback.read","path":READ,"methods":["GET"],"scope":"read","kind":"http"}));
        for (id, path) in [
            ("media.playback.open", OPEN),
            ("media.playback.event", EVENT),
        ] {
            routes.push(
                json!({"id":id,"path":path,"methods":["POST"],"scope":"write","kind":"http"}),
            );
        }
    }
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": {
            "id": capability, "version": "1.0.0", "contract": {"major": 1, "minor": 6},
            "implementation": implementation, "origin": {"kind": "in-tree"}, "entrypoint": "probe",
            "provides": [{"contract": "org.ozma.controller.probe", "major": 1, "minor": 0}],
            "requires": [], "resources": resources, "routes": routes, "events": {"publish": [], "subscribe": []},
            "dispatch": {"template": {"id": "controller.probe", "revision": "1"}, "instance_key": "singleton"},
            "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
        },
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    })).unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", "progress-test", &[42; 32]).unwrap();
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: "progress-test".into(),
        public_key,
    }])
    .unwrap();
    (doc, verifier)
}

async fn router(progress: Arc<Progress>) -> (Router, CoreAuth) {
    let (doc, verifier) = signed(false);
    let host = Host::new(
        HostConfig::new(legacy::media_abi16_descriptor()),
        verifier,
        Arc::new(NoCoreService),
    );
    let ticket = host.admit(&doc).unwrap();
    host.attach_in_process_at(&ticket, progress.clone(), 6);
    host.activate(&ticket).await.unwrap();
    assert_eq!(host.negotiated_minor("probe", ticket.generation), Some(6));

    controller(
        host,
        ticket.manifest.clone(),
        &progress.db.0,
        Implementation::RustInproc,
        ErrorProfile::Legacy,
    )
}

fn process_config(name: &str, plain_http: bool) -> HostConfig {
    let mut config = HostConfig::new(legacy::media_abi16_descriptor());
    config.route_policy = ozma_capability::set::RoutePolicy::from_value(&json!({
        "unauthenticated":{(name):{"write_routes":jellyfin_writes().chain(LOGIN).chain(CAPABILITIES).collect::<Vec<_>>() }},
        "credential_routes":{(name):jellyfin_routes()}
    }))
    .unwrap();
    if name == "media" {
        config.plain_http = plain_http;
        let policy = &mut config.route_policy;
        policy
            .set_cookie
            .insert(name.into(), vec![ISSUE_ROUTE.into()]);
        if plain_http {
            policy
                .set_cookie_insecure
                .insert(name.into(), vec![ISSUE_ROUTE.into()]);
        }
        policy
            .set_cookie_names
            .insert(name.into(), vec!["ozma_media_content".into()]);
    }
    config
}

#[test]
fn inventory_matches_admitted_worker_routes() {
    use std::collections::BTreeSet;
    let output = std::process::Command::new("python3")
        .args(["-B", "scripts/media_route_coverage.py"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    for capability in ["media", "probe"] {
        let (doc, verifier) = signed_as(true, capability);
        let host = Host::new(
            process_config(capability, false),
            verifier,
            Arc::new(NoCoreService),
        );
        let ticket = host.admit(&doc).unwrap();
        let expected: BTreeSet<_> = report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| {
                Some((
                    row[capability].as_str()?,
                    row["path"].as_str().unwrap(),
                    row["method"].as_str().unwrap(),
                ))
            })
            .collect();
        let routes = serde_json::to_value(&ticket.manifest.routes).unwrap();
        let mut actual = BTreeSet::new();
        for route in routes.as_array().unwrap() {
            for method in route["methods"].as_array().unwrap() {
                assert!(actual.insert((
                    route["id"].as_str().unwrap(),
                    route["path"].as_str().unwrap(),
                    method.as_str().unwrap()
                )));
            }
        }
        assert_eq!(actual, expected, "{capability}");
    }
}

fn controller(
    host: Host,
    manifest: Arc<Manifest>,
    dir: &Path,
    implementation: Implementation,
    profile: ErrorProfile,
) -> (Router, CoreAuth) {
    let (users, keys) = if dir.join("media.env").is_file() {
        (
            dir.join("state/users.json"),
            KeyPaths::in_dir(&dir.join("state")),
        )
    } else {
        let users = dir.join("users.json");
        fs::write(
            &users,
            json!({"users": [
                {"id":"fixture-user-1", "username":"first", "role":"owner"},
                {"id":"fixture-user-2", "username":"second", "role":"member"},
                {"id":"alice", "username":"alice", "role":"member"},
                {"id":"bob", "username":"bob", "role":"member"}
            ]})
            .to_string(),
        )
        .unwrap();
        (users, KeyPaths::in_dir(&dir.join("keys")))
    };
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
    let verifier: Arc<dyn ozma_capability::edge::Authenticator> =
        Arc::new(CoreAuthenticator(auth.clone()));
    #[cfg(target_os = "linux")]
    let verifier = unix::tickets::wrap(dir, verifier);
    let edge = Edge::new(host, verifier);
    let legacy = legacy::document(&legacy::launcher_digest())
        .unwrap()
        .manifest;
    let gate = Arc::new(Gate::default());
    gate.open(implementation);
    let controller = ControllerEdge {
        core_auth: CoreAuthEdge {
            prepare: CoreEdge::new(
                auth.clone(),
                legacy_policy::routes(legacy::ROUTE_TIMEOUT_MS),
                legacy.routes.clone(),
            ),
            local_login: None,
        },
        split: Some(SplitEdge {
            gates: Arc::new([(manifest.id.clone(), gate)].into()),
            routes: Arc::new(RouteTable::new(vec![manifest], Arc::new(legacy))),
            auth: edge.auth.clone(),
            profile,
            cors: Default::default(),
        }),
        edge,
    };
    (controller.router(), auth)
}

async fn send(router: &Router, token: Option<&str>, raw: &str) -> (u16, Value) {
    send_to(router, PATH, token, raw).await
}

async fn send_to(router: &Router, path: &str, token: Option<&str>, raw: &str) -> (u16, Value) {
    let mut request = Request::post(path)
        .extension(ConnectInfo(ConnInfo {
            peer: "127.0.0.1:44000".parse().unwrap(),
            local: None,
        }))
        .header("content-type", "application/json")
        .header(
            "x-ozma-legacy-credential-authorization",
            "Bearer forged-carrier",
        );
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::from(raw.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    if path != PATH && status == 200 {
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn failed_commit_is_not_acknowledged_or_replayed_by_host() {
    let fixture = capture_fixture();
    let db = Arc::new(seeded(&fixture).0);
    let progress = Arc::new(Progress {
        db: db.clone(),
        now: Mutex::new(None),
    });
    let (router, auth) = router(progress.clone()).await;
    let token = auth.issue("fixture-user-1", &[Scope::Write]);
    let case = fixture
        .cases
        .iter()
        .find(|c| c.name == "insert below threshold")
        .unwrap();
    let before = progress_rows(&db.open());
    // A deferred violation surfaces only when the writer attempts to commit.
    db.open()
        .execute_batch(
            "CREATE TABLE absent_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE audit(id INTEGER REFERENCES absent_parent(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER reject_insert AFTER INSERT ON media_playback_progress
         BEGIN INSERT INTO audit VALUES(1); END;",
        )
        .unwrap();
    *progress.now.lock().unwrap() = Some(case.now.clone());
    let (status, _) = send(&router, Some(&token), &case.raw).await;
    assert_eq!(status, 500);
    assert!(progress.now.lock().unwrap().is_none());
    assert_eq!(progress_rows(&db.open()), before);
    db.open()
        .execute_batch("DROP TRIGGER reject_insert")
        .unwrap();
    // Only a fresh request after confirming rollback may commit the write.
    *progress.now.lock().unwrap() = Some(case.now.clone());
    assert_eq!(
        send(&router, Some(&token), &case.raw).await,
        (case.status, case.body.clone())
    );
    assert_eq!(progress_rows(&db.open()), case.rows);
}

#[tokio::test]
async fn authenticated_progress_post_matches_python() {
    let fixture: Fixture = capture_fixture();
    let db = Arc::new(seeded(&fixture).0);
    let rows = || progress_rows(&db.open());
    let progress = Arc::new(Progress {
        db: db.clone(),
        now: Mutex::new(None),
    });
    let (router, auth) = router(progress.clone()).await;

    // Preserve the claims but invalidate the signature on a real writer JWT.
    let mut invalid = auth.issue("fixture-user-1", &[Scope::Write]);
    let i = invalid.rfind('.').unwrap() + 1;
    invalid.replace_range(
        i..i + 1,
        if invalid.as_bytes()[i] == b'A' {
            "B"
        } else {
            "A"
        },
    );
    let valid = fixture.cases.iter().find(|c| c.status == 200).unwrap();
    let before = rows();
    for (token, status, dispatched) in [
        (invalid, 401, false),
        (auth.issue("fixture-user-1", &[Scope::Read]), 403, false),
        (auth.issue("fixture-user-2", &[Scope::Write]), 403, true),
    ] {
        *progress.now.lock().unwrap() = Some(valid.now.clone());
        assert_eq!(send(&router, Some(&token), &valid.raw).await.0, status);
        assert_eq!(progress.now.lock().unwrap().take().is_none(), dispatched);
        assert_eq!(rows(), before);
    }

    for case in fixture.cases {
        let token = case.auth.map(|a| {
            let scopes: Vec<Scope> = serde_json::from_value(json!(a.scopes)).unwrap();
            auth.issue(&a.principal_id, &scopes)
        });
        *progress.now.lock().unwrap() = Some(case.now);
        let got = send(&router, token.as_deref(), &case.raw).await;
        assert_eq!(got, (case.status, case.body), "{}", case.name);
        assert_eq!(
            progress.now.lock().unwrap().take().is_none(),
            !matches!(case.name.as_str(), "anonymous" | "read-only"),
            "{}",
            case.name
        );
        assert_eq!(rows(), case.rows, "{}", case.name);
    }
}
