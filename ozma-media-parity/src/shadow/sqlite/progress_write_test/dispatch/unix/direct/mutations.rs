// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test-only direct-play subset of PlaybackInfo, session events and Logout.
mod playing;
use super::*;
use crate::jellyfin::mutations::NewSession;
use rusqlite::OptionalExtension;

const ATTEMPTS: &str = "compat-posts";
const LOSE: &str = "lose-compat-response";

pub(super) fn after_commit(worker: &Writer) {
    if worker.root.join(LOSE).exists() {
        std::process::exit(LOST);
    }
}

pub(in super::super) fn error(status: u16, detail: &str) -> HttpResponse {
    HttpResponse::json(status, &json!({"detail":detail})).header("cache-control", "no-store")
}

pub(super) fn user(root: &Path, token: &str) -> rusqlite::Result<Option<String>> {
    stores::read(&root.join("compat/compat.sqlite"))?.query_row(
        "SELECT user_id FROM compat_tokens WHERE token_hash=? AND revoked_at IS NULL AND expires_at>?",
        rusqlite::params![format!("{:x}",Sha256::digest(token)),hls::prepare::transcode::now(root)?], |r| r.get(0)).optional()
}

pub(in super::super) async fn dispatch(
    worker: &Writer,
    request: HttpRequest,
    cx: &Cx,
) -> HttpResponse {
    let alias = usize::from(request.path.starts_with("/emby/"));
    let logout = request.route == LOGOUT[alias];
    let event = PLAYING.iter().position(|ids| ids[alias] == request.route);
    let operation = match event {
        Some(index) => b"ARS"[index],
        None if logout => b'L',
        None if request.route == INFO[alias] => b'P',
        _ => unreachable!(),
    };
    assert_eq!(request.method, Method::Post);
    let mask = credentials(&request, "jellyfin_token");
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(worker.root.join(ATTEMPTS))
        .unwrap()
        .write_all(&[operation, alias as u8, mask])
        .unwrap();
    let unavailable = || error(503, "storage unavailable");
    let unauthorized = || error(401, "Authentication required");
    let Some(credential) = request.context.credential else {
        return unauthorized();
    };
    // Only the two synthetic header formats emitted by this harness.
    let token = match credential.name.as_str() {
        "x-emby-token" => credential.value.as_str(),
        "authorization" => {
            let Some(value) = credential
                .value
                .strip_prefix("MediaBrowser Token=\"")
                .and_then(|s| s.strip_suffix('"'))
            else {
                return unauthorized();
            };
            value
        }
        _ => return unauthorized(),
    };
    let Ok(body) = request.body.bytes().await else {
        return error(422, "Invalid request");
    };
    if !bound(worker, cx) {
        return unavailable();
    }
    let viewer = match user(&worker.root, token) {
        Ok(Some(id)) => id,
        Ok(None) => return unauthorized(),
        Err(_) => return unavailable(),
    };
    if !logout && worker.root.join("private/connection/transcode").is_file() {
        let item = request
            .path
            .strip_prefix("/emby")
            .unwrap_or(&request.path)
            .strip_prefix("/Items/")
            .and_then(|s| s.strip_suffix("/PlaybackInfo"));
        let reply =
            hls::prepare::transcode::dispatch(worker, cx, &viewer, token, item, event, &body).await;
        if matches!(reply.status, 200 | 204) {
            after_commit(worker);
        }
        return reply;
    }
    if let Some(index) = event {
        if !matches!(viewer.as_str(), "edge" | "alice") {
            return error(404, "Playback session is unavailable");
        }
        return playing::record(worker, cx, &viewer, token, index, &body);
    }
    if viewer != "alice" && !(logout && connection::viewer(worker, &viewer).is_some()) {
        return error(403, "Media catalog is not bound to this user");
    }
    let run = format!(
        "{:x}",
        Sha256::digest(worker.root.as_os_str().as_encoded_bytes())
    );
    let Ok(mut writer) = FixtureWriter::open(&worker.root.join("compat"), &run, &viewer) else {
        return unavailable();
    };
    if logout {
        if !bound(worker, cx) {
            return unavailable();
        }
        return match writer.revoke_login(token) {
            Ok(true) => {
                after_commit(worker);
                HttpResponse::new(204, Vec::new())
            }
            Ok(false) => unauthorized(),
            Err(_) => unavailable(),
        };
    }
    let Some(item) = request
        .path
        .strip_prefix("/emby")
        .unwrap_or(&request.path)
        .strip_prefix("/Items/")
        .and_then(|s| s.strip_suffix("/PlaybackInfo"))
    else {
        return error(404, "Item not found");
    };
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase", deny_unknown_fields)]
    struct Info {
        user_id: Option<String>,
        media_source_id: Option<String>,
    }
    let Ok(info) = serde_json::from_slice::<Info>(&body) else {
        return error(422, "Invalid request");
    };
    if info.user_id.as_deref().is_some_and(|id| id != "alice") {
        return error(404, "User not found");
    }
    if info.media_source_id.as_deref().is_some_and(|id| id != item) {
        return error(404, "Media source is unavailable");
    }
    // Exclude grant changes until the synthetic session and ticket are committed.
    let mut index = ManuallyDrop::new(Scratch(worker.root.join("index"))).open();
    let Ok(tx) = index.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
        return unavailable();
    };
    let viewer = crate::shadow::ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "alice".into(),
    };
    if !matches!(
        crate::shadow::sqlite::handoff_binding_active(
            &tx,
            &viewer,
            "direct",
            "rev",
            "direct-grant"
        ),
        Ok(true)
    ) {
        return error(404, "No ready direct-play offer is available");
    }
    let catalog = Catalog {
        viewer: "alice",
        scope: SCOPE,
        users: &["alice".into(), "bob".into()],
    };
    let Some(stream) = worker.direct.get() else {
        return unavailable();
    };
    let path = format!("/Videos/{item}/stream");
    let headers = [("x-emby-token".into(), token.to_owned())];
    let Ok((response, transfer)) = stream.begin(&catalog, &path, None, &headers) else {
        return unavailable();
    };
    if transfer.is_none() {
        return error(response.status, "Media source is unavailable");
    }
    if !bound(worker, cx) {
        return unavailable();
    }
    let spec = NewSession {
        item,
        offer: "direct",
        grant: "direct-grant",
        device_id: "synthetic",
        device_name: "fixture",
        duration_ticks: None,
    };
    let Ok((ticket, session)) = writer.playback_info(token, spec, 300) else {
        return unavailable();
    };
    after_commit(worker);
    if !bound(worker, cx) {
        return unavailable();
    }
    let url =
        format!("{path}?Static=true&MediaSourceId={item}&PlaySessionId={session}&api_key={ticket}");
    HttpResponse::json(
        200,
        &json!({
            "PlaySessionId":session,
            "MediaSources":[{"Id":item,"SupportsDirectPlay":true,"DirectStreamUrl":url}]
        }),
    )
    .header("cache-control", "private, no-store")
}

async fn exchange(
    worker: &Generation,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
    status: u16,
) -> (String, String) {
    let addr = worker.router.addr;
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n{headers}Content-Length: {}\r\n\r\n{body}",body.len());
    let mut bytes = Vec::new();
    timeout(LIMIT, async {
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket.write_all(request.as_bytes()).await.unwrap();
        socket.take(8193).read_to_end(&mut bytes).await.unwrap();
    })
    .await
    .unwrap();
    assert!(bytes.len() <= 8192);
    hls::contained(&bytes, None);
    let (head, body) = std::str::from_utf8(&bytes)
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    assert_eq!(
        head.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap(),
        status
    );
    (head.into(), body.into())
}

pub(in super::super) struct Peer {
    item: String,
    login: String,
    other: String,
    attempts: Vec<u8>,
}

impl Peer {
    pub(in super::super) fn new(root: &Path) -> Self {
        let (item, login, other, _, _) = logins(root);
        Self {
            item,
            login,
            other,
            attempts: vec![],
        }
    }
    pub(in super::super) async fn post(
        &mut self,
        worker: &Generation,
        alias: bool,
        logout: bool,
        who: &str,
        user_id: &str,
        status: u16,
    ) -> Option<String> {
        let prefix = if alias { "/emby" } else { "" };
        let (path, body) = if logout {
            (format!("{prefix}/Sessions/Logout"), String::new())
        } else {
            (
                format!("{prefix}/Items/{}/PlaybackInfo", self.item),
                json!({"UserId":user_id,"MediaSourceId":self.item}).to_string(),
            )
        };
        let (headers, mask) = match who {
            "alice" if alias => (
                format!("Authorization: MediaBrowser Token=\"{}\"\r\n", self.login),
                4,
            ),
            "alice" => (format!("X-Emby-Token: {}\r\n", self.login), 2),
            "bob" => (
                format!(
                    "Authorization: MediaBrowser Token=\"{}\"\r\nX-Emby-Token: {}\r\n",
                    self.login, self.other
                ),
                6,
            ),
            "" => (String::new(), 0),
            _ => unreachable!(),
        };
        let (head, body) = exchange(worker, "POST", &path, &headers, &body, status).await;
        for secret in [&self.login, &self.other] {
            assert!(!head.contains(secret) && !body.contains(secret));
        }
        self.attempts
            .extend([if logout { b'L' } else { b'P' }, alias as u8, mask]);
        assert_eq!(fs::read(worker.root.join(ATTEMPTS)).unwrap(), self.attempts);
        assert!(!head.contains("api_key="));
        if status != 200 {
            assert!(!body.contains("api_key="));
            if status == 204 {
                assert!(body.is_empty());
            }
            return None;
        }
        assert!(head
            .to_ascii_lowercase()
            .contains("cache-control: private, no-store"));
        let result: Value = serde_json::from_str(&body).unwrap();
        let session = result["PlaySessionId"].as_str().unwrap();
        let url = result["MediaSources"][0]["DirectStreamUrl"]
            .as_str()
            .unwrap();
        let prefix = format!(
            "/Videos/{}/stream?Static=true&MediaSourceId={}&PlaySessionId={session}&api_key=",
            self.item, self.item
        );
        let ticket = url.strip_prefix(&prefix).unwrap();
        assert!(
            ticket.len() == 43
                && ticket
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        );
        Some(url.into())
    }

    fn rows(&self, root: &Path, expected: (i64, i64, i64, i64)) {
        let db = stores::read(&root.join("compat/compat.sqlite")).unwrap();
        let counts = db.query_row("SELECT (SELECT count(*) FROM compat_stream_tickets),
            (SELECT count(*) FROM compat_sessions), (SELECT count(*) FROM compat_sessions WHERE state='stopped'),
            (SELECT count(*) FROM compat_tokens WHERE user_id='alice' AND revoked_at IS NOT NULL)",[],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(counts, expected);
        assert_eq!(fs::read(root.join(ATTEMPTS)).unwrap(), self.attempts);
    }
}

pub(in super::super) async fn range(worker: &Generation, url: &str, status: u16) {
    let (head, body) = exchange(worker, "GET", url, "Range: bytes=5-10\r\n", "", status).await;
    let ticket = url.split_once("api_key=").unwrap().1;
    assert!(!head.contains(ticket) && !body.contains(ticket));
    if status == 206 {
        assert!(head
            .to_ascii_lowercase()
            .contains("content-range: bytes 5-10/16"));
        assert_eq!(body, "56789a");
    } else {
        assert_ne!(body, "56789a");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_info_ticket_and_logout_survive_reopen() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut peer = Peer::new(&root);
    let mut first = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    peer.post(&first, false, false, "", "alice", 401).await;
    peer.post(&first, true, false, "alice", "bob", 404).await;
    peer.post(&first, false, false, "bob", "alice", 403).await;
    peer.post(&first, false, true, "bob", "", 403).await;
    let epoch = root
        .join("compat")
        .join(ozma_capability::leases::EPOCH_FILE);
    fs::write(&epoch, "99").unwrap();
    peer.post(&first, true, false, "alice", "alice", 503).await;
    fs::write(&epoch, "1").unwrap();
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let revoke = |at: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND grant_id='direct-grant'",rusqlite::params![at,SCOPE]).unwrap(),1);
    };
    revoke(Some("2020-01-01T00:00:00+00:00"));
    peer.post(&first, false, false, "alice", "alice", 404).await;
    revoke(None);
    peer.rows(&root, (0, 0, 0, 0));
    let url = peer
        .post(&first, false, false, "alice", "alice", 200)
        .await
        .unwrap();
    peer.rows(&root, (1, 1, 0, 0));
    range(&first, &url, 206).await;
    let second = peer
        .post(&first, true, false, "alice", "alice", 200)
        .await
        .unwrap();
    assert!(url != second);
    peer.rows(&root, (2, 2, 0, 0));
    fs::write(&epoch, "99").unwrap();
    peer.post(&first, false, true, "alice", "", 503).await;
    fs::write(&epoch, "1").unwrap();
    peer.rows(&root, (2, 2, 0, 0));
    range(&first, &second, 206).await;
    peer.post(&first, true, true, "alice", "", 204).await;
    peer.rows(&root, (0, 2, 2, 1));
    for path in [&url, &second] {
        range(&first, path, 401).await;
    }
    first.retire(false).await;
    let mut next = Generation::with_profile(&root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    peer.rows(&root, (0, 2, 2, 1));
    for path in [&url, &second] {
        range(&next, path, 401).await;
    }
    peer.post(&next, false, false, "alice", "alice", 401).await;
    next.retire(false).await;
    peer.rows(&root, (0, 2, 2, 1));
    assert_eq!(fs::read(root.join(LOG)).unwrap(), b"C\x01".repeat(6));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_compatibility_replies_are_not_replayed() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut peer = Peer::new(&root);
    let fault = root.join(LOSE);
    fs::write(&fault, []).unwrap();
    for generation in [1, 2] {
        let mut worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        let logout = generation == 2;
        if logout {
            peer.rows(&root, (1, 1, 0, 0));
        }
        peer.post(&worker, false, logout, "alice", "alice", 504)
            .await;
        worker.retire(true).await;
        peer.rows(&root, if logout { (0, 1, 1, 1) } else { (1, 1, 0, 0) });
    }
    fs::remove_file(fault).unwrap();
    let mut worker = Generation::with_profile(&root, 3, ErrorProfile::A4)
        .await
        .unwrap();
    peer.rows(&root, (0, 1, 1, 1));
    peer.post(&worker, false, false, "alice", "alice", 401)
        .await;
    worker.retire(false).await;
    peer.rows(&root, (0, 1, 1, 1));
}
