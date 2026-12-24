// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::{read_blocks, read_package, ASSET, GRANT, MISSING};
use async_trait::async_trait;
use ozma_capability::{
    capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse, ResponseBody},
    context::{AuthMethod, PrincipalKind},
    edge::Edge,
    host::{Host, HostConfig, NoCoreService},
    manifest::ManifestDocument,
    scopes::Scope,
    signing::{sign_with_seed, ManifestKey, ManifestVerifier},
};
use ozma_controller_auth::{
    authn::{AuthConfig, CoreAuth, NodeTokens},
    sessions::SessionStore,
    users::UserStore,
    CoreAuthenticator,
};
use ozma_controller_keystore::{revocation::RevocationList, JwtKeyRing, KeyPaths};
use ozma_media_parity::hls_jobs::{Grant, Queue};
use serde_json::{json, Value};
use std::{
    fs,
    net::SocketAddr,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

const VIEWER: &str = "fixture-user-1";
const OTHER: &str = "fixture-user-2";
const ROUTE: &str = "media.hls.session_id.asset_path.read";
const CACHE: &str = "private, no-store";
const PLAYLIST: &str = "application/vnd.apple.mpegurl";
const WAIT: Duration = Duration::from_secs(15);

struct NoNodes;
impl NodeTokens for NoNodes {
    fn find_by_token(&self, _: &str) -> Option<String> {
        None
    }
}

fn authentication(root: &Path) -> CoreAuth {
    let users = root.join("users.json");
    fs::write(
        &users,
        json!({"users":[
            {"id":VIEWER,"username":"first","role":"owner"},
            {"id":OTHER,"username":"second","role":"guest"}
        ]})
        .to_string(),
    )
    .unwrap();
    let keys = KeyPaths::in_dir(&root.join("keys"));
    CoreAuth::new(
        AuthConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(UserStore::open(users)),
        Arc::new(JwtKeyRing::open(&keys).unwrap()),
        Arc::new(RevocationList::open(keys.jwt_revocations()).unwrap()),
        Arc::new(SessionStore::new(60)),
        Arc::new(NoNodes),
    )
}

use ozma_media_parity::hls_jobs::subtitles::{captioned_master, Bundle, Fixture, MAX_BUNDLE};

struct Worker {
    captions: Arc<Vec<Bundle>>,
    queue: Arc<Queue>,
    grant: Grant,
    session: String,
    calls: AtomicUsize,
    // Installed only by the test, after all normal transfers have completed.
    pause: Mutex<Option<mpsc::Receiver<()>>>,
}

fn denied(status: u16, detail: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":detail})).header("cache-control", CACHE)
}

fn success(mime: &str, length: usize) -> HttpResponse {
    HttpResponse::new(200, Vec::new())
        .header("cache-control", CACHE)
        .header("content-type", mime)
        .header("content-length", &length.to_string())
        .header("x-content-type-options", "nosniff")
}

#[async_trait]
impl Capability for Worker {
    async fn http(&self, request: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.route, ROUTE);
        assert!(request.header("authorization").is_none());
        let context = &request.context;
        if context.auth_method != Some(AuthMethod::Jwt)
            || !context
                .principal
                .as_ref()
                .is_some_and(|p| p.kind == PrincipalKind::User && p.id.as_wire() == VIEWER)
        {
            return Ok(denied(
                403,
                "HLS session is not bound to this authenticated user",
            ));
        }
        let Some(asset) = request
            .path
            .strip_prefix(&format!("/api/v1/media/hls/{}/", self.session))
        else {
            return Ok(denied(404, MISSING));
        };
        let Ok(job) = self.queue.published(&self.grant) else {
            return Ok(denied(404, GRANT));
        };
        if let Some(key) = asset.strip_prefix("subtitles/") {
            let Some((language, name)) = key.split_once('/') else {
                return Ok(denied(404, ASSET));
            };
            let Some(bundle) = self.captions.iter().find(|b| b.track.language == language) else {
                return Ok(denied(404, ASSET));
            };
            let Ok(bytes) = bundle.read(name) else {
                return Ok(denied(404, ASSET));
            };
            let mut response = success(
                if name == "captions.vtt" {
                    "text/vtt; charset=utf-8"
                } else {
                    PLAYLIST
                },
                bytes.len(),
            );
            response.body = ResponseBody::Full(bytes.into());
            return Ok(response);
        }
        let Ok(package) = job.wait().await else {
            return Ok(denied(404, GRANT));
        };
        let package = package.to_owned();
        let captions = self.captions.clone();
        let asset = asset.to_owned();
        let queue = self.queue.clone();
        let grant = self.grant.clone();
        let mut pause = self.pause.lock().unwrap().take();
        let (head, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let current = || queue.published(&grant).is_ok();
            let root = queue.directory();
            if !asset.ends_with(".ts") {
                let file = if asset == "raw-master.m3u8" {
                    "master.m3u8"
                } else {
                    &asset
                };
                let bytes = read_package(root, &package, file, current, |_| {}).and_then(|raw| {
                    if asset == "master.m3u8" {
                        captioned_master(&raw, &captions, &grant).map_err(|_| ASSET)
                    } else {
                        Ok(raw)
                    }
                });
                let reply = match bytes {
                    Ok(bytes) => {
                        let mut response = success(PLAYLIST, bytes.len());
                        response.body = ResponseBody::Full(bytes.into());
                        response
                    }
                    Err(reason) => denied(404, reason),
                };
                let _ = head.send(reply);
                return;
            }
            let (tx, body) = tokio::sync::mpsc::channel(1);
            let mut pending = Some((head, body));
            let result = read_blocks(root, &package, &asset, current, |length, block| {
                if let Some((head, body)) = pending.take() {
                    let mut reply = success("video/mp2t", length);
                    reply.body = ResponseBody::Stream(body);
                    head.send(reply).map_err(|_| ASSET)?;
                }
                tx.blocking_send(block.to_vec().into()).map_err(|_| ASSET)?;
                if let Some(gate) = pause.take() {
                    gate.recv_timeout(WAIT).map_err(|_| ASSET)?;
                }
                Ok(())
            });
            // Once the headers are sent, a failed check closes the body short.
            if let (Some((head, _)), Err(reason)) = (pending, result) {
                let _ = head.send(denied(404, reason));
            }
        });
        Ok(rx.await.unwrap_or_else(|_| denied(503, ASSET)))
    }
}

async fn router(worker: Arc<Worker>, auth: CoreAuth) -> axum::Router {
    let media: Value =
        serde_json::from_str(include_str!("../../../capabilities/media/manifest.json")).unwrap();
    let route = media["manifest"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == ROUTE)
        .unwrap();
    let mut doc = ManifestDocument::from_value(json!({
        "schema":"org.ozma.controller-capability/1",
        "manifest":{"id":"probe","version":"1.0.0","contract":{"major":1,"minor":6},
        "implementation":"rust-inproc","origin":{"kind":"in-tree"},"entrypoint":"probe",
        "provides":[{"contract":"org.ozma.controller.probe","major":1,"minor":0}],
        "requires":[],"resources":[],"routes":[route],"events":{"publish":[],"subscribe":[]},
        "dispatch":{"template":{"id":"controller.probe","revision":"1"},"instance_key":"singleton"},
        "lifecycle":{"health_timeout_ms":2000,"drain_timeout_ms":500}},
        "signatures":[{"algorithm":"ed25519","key_id":"placeholder","signature":"00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", "hls-test", &[42; 32]).unwrap();
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: "hls-test".into(),
        public_key,
    }])
    .unwrap();
    let mut config = HostConfig::new(ozma_controller::legacy::media_abi16_descriptor());
    config.stream_window = 2;
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    let ticket = host.admit(&doc).unwrap();
    host.attach_in_process_at(&ticket, worker, 6);
    host.activate(&ticket).await.unwrap();
    Edge::new(host, Arc::new(CoreAuthenticator(auth))).router()
}

struct Reply {
    headers: String,
    reader: BufReader<TcpStream>,
}

impl Reply {
    fn header(&self, name: &str, value: &str) {
        let prefix = format!("{name}: ");
        let actual: Vec<_> = self
            .headers
            .lines()
            .filter_map(|line| line.strip_prefix(&prefix))
            .collect();
        assert_eq!(actual, [value], "{name}");
    }

    async fn body(self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.reader
            .take((16 << 20) + 1)
            .read_to_end(&mut bytes)
            .await
            .unwrap();
        assert!(bytes.len() <= 16 << 20);
        bytes
    }
}

async fn get(addr: SocketAddr, path: &str, token: Option<&str>, status: u16) -> Reply {
    let mut reader = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let bearer = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{bearer}X-Ozma-User-Id: {VIEWER}\r\nConnection: close\r\n\r\n");
    reader.write_all(request.as_bytes()).await.unwrap();
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).await.unwrap() > 0 && headers.len() < 8192);
    }
    assert_eq!(
        headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap(),
        status,
        "{path}"
    );
    Reply {
        headers: headers.to_ascii_lowercase(),
        reader,
    }
}

// Parse just the quoted attributes in the fixed subtitle rendition profile.
fn attribute<'a>(line: &'a str, key: &str) -> &'a str {
    let prefix = format!("{key}=\"");
    let mut values = line
        .split(',')
        .filter_map(|field| field.strip_prefix(&prefix)?.strip_suffix('"'));
    let value = values.next().unwrap();
    assert!(values.next().is_none());
    value
}

async fn player(root: &Path, input: &str, subtitles: bool) -> Vec<u8> {
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .current_dir(root)
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-allowed_extensions",
            "m3u8,ts,vtt",
            "-i",
            input,
        ]);
    if subtitles {
        command.args(["-map", "0:s:0", "-c:s", "webvtt", "-f", "webvtt", "pipe:1"]);
    } else {
        command.args(["-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"]);
    }
    let result = timeout(WAIT, command.output()).await.unwrap().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

async fn discover(addr: SocketAddr, base: &str, viewer: &str, other: &str, root: &Path) {
    let response = get(addr, &format!("{base}master.m3u8"), Some(viewer), 200).await;
    response.header("content-type", PLAYLIST);
    response.header("cache-control", CACHE);
    response.header("x-content-type-options", "nosniff");
    let master = String::from_utf8(response.body().await).unwrap();
    assert!(master.starts_with("#EXTM3U\n"));
    assert!(!master.contains(viewer));
    let variant = master
        .lines()
        .find(|l| l.starts_with("#EXT-X-STREAM-INF:"))
        .unwrap();
    let group = attribute(variant, "SUBTITLES");
    let tracks: Vec<_> = master
        .lines()
        .filter(|l| {
            l.starts_with("#EXT-X-MEDIA:TYPE=SUBTITLES,") && attribute(l, "GROUP-ID") == group
        })
        .collect();
    assert_eq!(tracks.len(), 2);
    fs::write(root.join("master.m3u8"), &master).unwrap();
    for (language, name, first, last) in [
        ("fr", "French", "Bonjour", "Café à Paris"),
        ("en", "English", "Good morning", "Line one\nLine two"),
    ] {
        let track = tracks
            .iter()
            .find(|l| attribute(l, "LANGUAGE") == language)
            .unwrap();
        assert_eq!(attribute(track, "NAME"), name);
        let uri = attribute(track, "URI");
        assert!(matches!(
            uri,
            "subtitles/eng/index.m3u8" | "subtitles/fra/index.m3u8"
        ));
        let path = format!("{base}{uri}");
        let playlist = get(addr, &path, Some(viewer), 200).await;
        playlist.header("content-type", PLAYLIST);
        playlist.header("cache-control", CACHE);
        playlist.header("x-content-type-options", "nosniff");
        let bytes = playlist.body().await;
        let text = std::str::from_utf8(&bytes).unwrap();
        let segments: Vec<_> = text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        assert_eq!(segments, ["captions.vtt"]);
        let dir = uri.rsplit_once('/').unwrap().0;
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(uri), &bytes).unwrap();
        let segment = format!("{base}{dir}/{}", segments[0]);
        for url in [&path, &segment] {
            get(addr, url, None, 401).await;
            get(addr, url, Some(other), 403).await;
        }
        let response = get(addr, &segment, Some(viewer), 200).await;
        response.header("content-type", "text/vtt; charset=utf-8");
        response.header("cache-control", CACHE);
        response.header("x-content-type-options", "nosniff");
        let vtt = response.body().await;
        let cues = std::str::from_utf8(&vtt).unwrap();
        assert!(cues.contains(first) && cues.contains(last));
        fs::write(root.join(dir).join(segments[0]), &vtt).unwrap();
        assert_eq!(player(root, uri, true).await, vtt);
    }
}

async fn exercise(addr: SocketAddr, worker: &Worker, auth: &CoreAuth, package: &Path) {
    let base = format!("/api/v1/media/hls/{}/", worker.session);
    let master = format!("{base}master.m3u8");
    let raw_master = format!("{base}raw-master.m3u8");
    let segment = format!("{base}720p/segment_00000.ts");
    let viewer = auth.issue(VIEWER, &[Scope::Read]);
    let other = auth.issue(OTHER, &[Scope::Read]);
    let revoked = auth.issue(VIEWER, &[Scope::Read]);
    assert!(auth.verify_token(&revoked).is_some());
    auth.revoke_token(&revoked).unwrap();
    for token in [None, Some("invalid"), Some(revoked.as_str())] {
        let denial = get(addr, &master, token, 401).await;
        assert!(denial.body().await.len() < 4096);
    }
    let no_scope = auth.issue(VIEWER, &[]);
    get(addr, &master, Some(&no_scope), 403).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
    let variant = format!("{base}720p/index.m3u8");
    for path in [&master, &raw_master, &variant, &segment] {
        let denial = get(addr, path, Some(&other), 403).await;
        denial.header("cache-control", CACHE);
        assert_eq!(
            serde_json::from_slice::<Value>(&denial.body().await).unwrap(),
            json!({"detail":"HLS session is not bound to this authenticated user"})
        );
    }
    assert_eq!(worker.calls.load(Ordering::SeqCst), 4);
    let playback = worker.queue.directory().join("playback");
    fs::create_dir_all(playback.join("720p")).unwrap();
    discover(addr, &base, &viewer, &other, &playback).await;
    for path in [
        format!("{base}private.txt"),
        format!("{base}subtitles/jpn/captions.vtt"),
        format!("{base}subtitles/eng/private.txt"),
        format!("{base}720p/segment_99999.ts"),
        format!("/api/v1/media/hls/{}/master.m3u8", "f".repeat(32)),
    ] {
        get(addr, &path, Some(&viewer), 404)
            .await
            .header("cache-control", CACHE);
    }
    for asset in [
        "master.m3u8",
        "720p/index.m3u8",
        "720p/segment_00000.ts",
        "720p/segment_00001.ts",
    ] {
        let expected = fs::read(package.join(asset)).unwrap();
        let raw = if asset == "master.m3u8" {
            "raw-master.m3u8"
        } else {
            asset
        };
        let reply = get(addr, &format!("{base}{raw}"), Some(&viewer), 200).await;
        reply.header("cache-control", CACHE);
        reply.header(
            "content-type",
            if asset.ends_with(".ts") {
                "video/mp2t"
            } else {
                PLAYLIST
            },
        );
        reply.header("content-length", &expected.len().to_string());
        reply.header("x-content-type-options", "nosniff");
        let actual = reply.body().await;
        assert!(actual == expected, "body mismatch: {asset}");
        fs::write(playback.join(raw), actual).unwrap();
    }
    player(&playback, "master.m3u8", false).await;
    if std::env::var_os("OZMA_TEST_CHROMIUM_CAPTIONS").is_some() {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/check_browser_captions.py");
        let python =
            std::env::var_os("OZMA_PLAYWRIGHT_PYTHON").unwrap_or_else(|| "/usr/bin/python3".into());
        let mut child = tokio::process::Command::new(python);
        child
            .args(["-EPB"])
            .arg(script)
            .current_dir(&playback)
            .kill_on_drop(true);
        assert!(timeout(Duration::from_secs(25), child.status())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
    fs::remove_dir_all(playback).unwrap();
    let (resume, gate) = mpsc::channel();
    *worker.pause.lock().unwrap() = Some(gate);
    let mut response = get(addr, &segment, Some(&viewer), 200).await;
    let expected = fs::read(package.join("720p/segment_00000.ts")).unwrap();
    response.header("content-length", &expected.len().to_string());
    let mut first = vec![0; 65536];
    response.reader.read_exact(&mut first).await.unwrap();
    assert!(first == expected[..65536] && expected.len() > first.len());
    worker.grant.revoke();
    resume.send(()).unwrap();
    get(
        addr,
        &format!("{base}subtitles/fra/captions.vtt"),
        Some(&viewer),
        404,
    )
    .await;
    let err = response.reader.read_u8().await.unwrap_err();
    assert!(matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
    for path in [&master, &raw_master, &variant, &segment] {
        let denial = get(addr, path, Some(&viewer), 404).await;
        denial.header("cache-control", CACHE);
        assert_eq!(
            serde_json::from_slice::<Value>(&denial.body().await).unwrap(),
            json!({"detail":GRANT})
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovered_hls_over_authenticated_host() {
    let queue = Queue::synthetic(1, 1, 16 << 20).await.unwrap();
    let grant = Grant::issue();
    queue.submit(&grant).unwrap().wait().await.unwrap();
    let queue = queue
        .interrupt()
        .await
        .reopen(std::slice::from_ref(&grant))
        .await
        .unwrap();
    let job = queue.published(&grant).unwrap();
    let package = job.wait().await.unwrap();
    let auth = authentication(queue.directory());
    let (fixture, _) = Fixture::synthetic().await.unwrap();
    let mut captions = Vec::new();
    for language in ["eng", "fra"] {
        captions.push(
            fixture
                .prepare(&grant, None, Some(language), MAX_BUNDLE)
                .await
                .unwrap()
                .publish()
                .unwrap(),
        );
    }
    let worker = Arc::new(Worker {
        captions: Arc::new(captions),
        queue: Arc::new(queue),
        grant,
        session: package.file_name().unwrap().to_str().unwrap().to_owned(),
        calls: AtomicUsize::new(0),
        pause: Mutex::default(),
    });
    let app = router(worker.clone(), auth.clone()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    timeout(
        Duration::from_secs(45),
        exercise(addr, &worker, &auth, package),
    )
    .await
    .unwrap();
    server.abort();
    let _ = server.await;
}
