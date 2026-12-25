// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded delivery of inspected synthetic HLS packages.
use super::{
    stores::{ASSETS, SESSION},
    *,
};
use crate::shadow::{grant_allows_playback, placement_source_grant_is_active, ShadowViewerBinding};
use axum::body::Bytes;
use ozma_capability::capability::ResponseBody;
use rusqlite::OptionalExtension;
use tokio::sync::mpsc;
pub(super) mod jellyfin;
pub(super) mod prepare;
mod streaming;
pub(super) mod ticket;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
};

const SCOPE: &str = "viewer:fixture-user-1";
const ASSET: &str = "HLS asset is unavailable";
const MISSING: &str = "HLS session is unavailable";
const GRANT: &str = "HLS playback grant is unavailable";
const STORAGE: &str = "storage unavailable";
const BLOCK: usize = 16 * 1024;

#[derive(Clone, Default)]
pub(super) struct Streams {
    stopping: tokio::sync::watch::Sender<bool>,
    tasks: Arc<Mutex<tokio::task::JoinSet<()>>>,
}

impl Streams {
    pub(super) async fn stop(&self) {
        self.stopping.send_replace(true);
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
    }

    fn start(&self, transfer: Transfer, tx: mpsc::Sender<Bytes>) {
        self.spawn(move |stop| transfer.pump(tx, stop));
    }

    pub(super) fn spawn<F>(&self, run: impl FnOnce(tokio::sync::watch::Receiver<bool>) -> F) -> bool
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut tasks = self.tasks.lock().unwrap();
        while let Some(result) = tasks.try_join_next() {
            result.unwrap();
        }
        let stop = self.stopping.subscribe();
        if *stop.borrow() {
            return false;
        }
        tasks.spawn(run(stop));
        true
    }
}

pub(super) fn contained(bytes: &[u8], token: Option<&str>) {
    for secret in [
        "forged-carrier",
        "Bearer ",
        "private-cookie",
        "lease_token",
        "token_digest",
    ]
    .into_iter()
    .chain(token)
    {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|part| part == secret.as_bytes()),
            "credential in HLS response"
        );
    }
}

fn authorize(
    root: &Path,
    session_id: &str,
) -> rusqlite::Result<Result<ticket::Binding, &'static str>> {
    let mut db = stores::read(&root.join("index/native.sqlite"))?;
    let tx = db.transaction()?;
    let viewer = ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load(&tx, &viewer)?;
    let package = root.join("hls").join(session_id);
    let session = tx
        .query_row(
            "SELECT offer_id,grant_id,offer_payload,expires_at,source_revision FROM media_hls_sessions
         WHERE session_id=? AND principal_scope=? AND state='ready' AND package_root=?",
            rusqlite::params![session_id, SCOPE, package.to_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((id, grant, payload, expires, revision)) = session else {
        return Ok(Err(MISSING));
    };
    let at = prepare::transcode::clock(root)?.map_or(live.now_ms, |t| t.timestamp_millis());
    if !chrono::DateTime::parse_from_rfc3339(&expires).is_ok_and(|t| t.timestamp_millis() > at) {
        return Ok(Err(MISSING));
    }
    // Existing HLS sessions retain their original offer and grant. A newly
    // selected grant for the same item must never substitute for that grant.
    let fingerprint = format!("{:x}", Sha256::digest(payload));
    let active = live.delivery_offers.iter().any(|o| {
        o.offer_id == id
            && o.source_revision == revision
            && o.offer_fingerprint == fingerprint
            && o.readiness == "ready"
            && placement_source_grant_is_active(&id)
            && live.catalog_items.iter().any(|i| {
                i.principal_scope == SCOPE
                    && i.provider == o.provider
                    && i.provider_item_id == o.provider_item_id
                    && i.freshness == "fresh"
                    && i.source_revision == o.source_revision
            })
            && live
                .offer_grants
                .iter()
                .any(|g| g.grant_id == grant && grant_allows_playback(g, o, SCOPE, at))
    });
    Ok(if active {
        Ok(ticket::Binding {
            session: session_id.into(),
            offer: id,
            grant,
            revision,
            fingerprint,
        })
    } else {
        Err(GRANT)
    })
}

// Open each allowlisted component relative to the preceding directory fd.
// The Unix harness already requires Linux /proc for the registry boot ID.
fn open_asset(cx: &Cx, session: &str, asset: &str) -> Option<File> {
    let leased = cx
        .core
        .leases()
        .into_iter()
        .find(|g| g.id == "hls-packages")?
        .path?;
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(leased)
        .ok()?;
    let mut parts = [session].into_iter().chain(asset.split('/')).peekable();
    while let Some(part) = parts.next() {
        let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(format!("/proc/self/fd/{}/{part}", file.as_raw_fd()))
            .ok()?;
        if file.metadata().ok()?.mode() & 0o077 != 0 {
            return None;
        }
    }
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || !(1..=1024 * 1024).contains(&meta.len()) {
        return None;
    }
    Some(file)
}

struct Transfer {
    compat: Option<jellyfin::Playback>,
    session: String,
    binding: Option<ozma_capability::context::SessionId>,
    worker: Writer,
    cx: Cx,
    asset: String,
    file: File,
    stamp: fs::Metadata,
    pins: Vec<String>,
    offset: usize,
}

impl Transfer {
    fn open(
        worker: &Writer,
        cx: &Cx,
        session: &str,
        asset: &str,
        binding: Option<ozma_capability::context::SessionId>,
    ) -> Option<Self> {
        let file = open_asset(cx, session, asset)?;
        let stamp = file.metadata().ok()?;
        let mut all: Value = if matches!(session, SESSION | ticket::SIBLING) {
            serde_json::from_slice(&fs::read(worker.root.join("private/hls-digests.json")).ok()?)
                .ok()?
        } else {
            prepare::pins(&worker.root, session)?
        };
        let pins: Vec<String> = serde_json::from_value(all[asset].take()).ok()?;
        if pins.len() != (stamp.len() as usize).div_ceil(BLOCK) {
            return None;
        }
        Some(Self {
            compat: None,
            session: session.into(),
            binding,
            worker: worker.clone(),
            cx: cx.clone(),
            asset: asset.into(),
            file,
            stamp,
            pins,
            offset: 0,
        })
    }

    fn check(&self) -> Result<(), &'static str> {
        self.worker.verified(&self.cx).map_err(|_| STORAGE)?;
        let live = authorize(&self.worker.root, &self.session).map_err(|_| STORAGE)??;
        if let Some(play) = &self.compat {
            play.check(&self.worker, &live)?;
        }
        if self.binding.as_ref().is_some_and(|id| id != &live.digest()) {
            return Err(GRANT);
        }
        let current = open_asset(&self.cx, &self.session, &self.asset)
            .ok_or(ASSET)?
            .metadata()
            .map_err(|_| ASSET)?;
        let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
        if stamp(&current) != stamp(&self.stamp) {
            return Err(ASSET);
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Bytes, &'static str> {
        self.check()?;
        let mut block = vec![0; BLOCK.min(self.stamp.len() as usize - self.offset)];
        self.file.read_exact(&mut block).map_err(|_| ASSET)?;
        if self.pins[self.offset / BLOCK] != format!("{:x}", Sha256::digest(&block)) {
            return Err(ASSET);
        }
        self.check()?;
        self.offset += block.len();
        Ok(block.into())
    }

    async fn pump(mut self, tx: mpsc::Sender<Bytes>, mut stop: tokio::sync::watch::Receiver<bool>) {
        let mut barrier = streaming::barrier(&self.worker.root).await;
        let outcome = tokio::select! {
            biased;
            _ = stop.changed() => b's',
            _ = tx.closed() => b'c',
            result = async {
                if let Some(socket) = &mut barrier {
                    use tokio::io::AsyncReadExt;
                    assert_eq!(timeout(LIMIT, socket.read_u8()).await.unwrap().unwrap(), 1);
                }
                pump_blocks(&tx, || {
                    if self.offset == self.stamp.len() as usize { return Ok(None); }
                    self.next().map(Some)
                }).await
            } => result,
        };
        drop(tx);
        drop(self);
        if let Some(socket) = barrier.as_mut() {
            use tokio::io::AsyncWriteExt;
            socket.write_u8(outcome).await.unwrap();
        }
    }
}

pub(super) async fn pump_blocks(
    tx: &mpsc::Sender<Bytes>,
    mut next: impl FnMut() -> Result<Option<Bytes>, &'static str>,
) -> u8 {
    while let Ok(permit) = tx.reserve().await {
        match next() {
            Ok(Some(block)) => permit.send(block),
            Ok(None) => return b'd',
            Err(_) => return b'r',
        }
    }
    b'c'
}

pub(super) fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
    assert!(request.header("cookie").is_none() && request.header(ticket::INTERNAL).is_none());
    assert!(request.headers.iter().all(|(_, v)| !v.contains("Bearer ")
        && !v.contains("forged-carrier")
        && !v.contains("private-cookie")
        && !v.contains("eyJhbGci")));
    let error = |status, message: &str| HttpResponse::json(status, &json!({"detail":message}));
    if auth.auth_method != "jwt"
        || auth.principal_kind != "user"
        || auth.principal_id != "fixture-user-1"
        || !auth
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "read" | "admin"))
    {
        return error(403, "HLS session is not bound to this authenticated user");
    }
    let Some((session, asset)) = request
        .path
        .strip_prefix(HLS)
        .and_then(|p| p.split_once('/'))
    else {
        return error(404, ASSET);
    };
    if !matches!(session, SESSION | ticket::SIBLING) && !prepare::valid_id(session)
        || session == ticket::SIBLING && worker.issuer.is_none()
    {
        return error(404, MISSING);
    }
    if !ASSETS.contains(&asset)
        && (matches!(session, SESSION | ticket::SIBLING)
            || !prepare::assets(true).any(|a| a == asset))
    {
        return error(404, ASSET);
    }
    let Some(mut transfer) =
        Transfer::open(worker, cx, session, asset, request.context.session.clone())
    else {
        return error(404, ASSET);
    };
    let length = transfer.stamp.len() as usize;
    let first = match transfer.next() {
        Ok(bytes) => bytes,
        Err(detail) => return error(if detail == STORAGE { 503 } else { 404 }, detail),
    };
    let response = if asset.ends_with(".ts") {
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(first).unwrap();
        let mut reply = HttpResponse::new(200, Bytes::new()).header("content-type", "video/mp2t");
        reply.body = ResponseBody::Stream(rx);
        worker.streams.start(transfer, tx);
        reply
    } else if first.len() == length {
        HttpResponse::new(200, first).header("content-type", "application/vnd.apple.mpegurl")
    } else {
        return error(404, ASSET);
    };
    response
        .header("content-length", &length.to_string())
        .header("cache-control", "private, no-store")
        .header("x-content-type-options", "nosniff")
}

async fn get(worker: &Generation, asset: &str, token: Option<&str>) -> (u16, String, Vec<u8>) {
    exchange(
        &worker.router,
        &format!("{HLS}{SESSION}/{asset}"),
        token,
        "",
    )
    .await
}

pub(super) async fn delivered(worker: &Generation, token: &str) {
    for asset in ASSETS {
        let (status, headers, body) = get(worker, asset, Some(token)).await;
        assert_eq!(status, 200, "{asset}");
        let expected = fs::read(worker.root.join("hls").join(SESSION).join(asset)).unwrap();
        assert!(body == expected, "different bytes for {asset}");
        let mime = if asset.ends_with(".ts") {
            "video/mp2t"
        } else {
            "application/vnd.apple.mpegurl"
        };
        for header in [
            format!("content-type: {mime}"),
            format!("content-length: {}", body.len()),
            "cache-control: private, no-store".into(),
            "x-content-type-options: nosniff".into(),
        ] {
            assert!(
                headers.lines().any(|h| h.eq_ignore_ascii_case(&header)),
                "missing {header}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leased_hls_delivery_across_retirement() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut first = Generation::start(&root, 1).await;
    let token = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let other = first.auth.issue("fixture-user-2", &[Scope::Read]);
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    for asset in ASSETS {
        for (credential, expected) in [
            (None, 401),
            (Some(write.as_str()), 403),
            (Some(other.as_str()), 403),
        ] {
            let (status, _, body) = get(&first, asset, credential).await;
            assert_eq!(status, expected);
            assert!(serde_json::from_slice::<Value>(&body).is_ok());
        }
    }
    delivered(&first, &token).await;
    first.retire(false).await;
    assert_eq!(get(&first, ASSETS[0], Some(&token)).await.0, 503);
    let mut next = Generation::start(&root, 2).await;
    delivered(&next, &token).await;
    let epoch = root.join("hls").join(ozma_capability::leases::EPOCH_FILE);
    assert_eq!(fs::read(&epoch).unwrap(), b"2");
    fs::write(&epoch, "1").unwrap();
    for asset in ASSETS {
        assert_eq!(get(&next, asset, Some(&token)).await.0, 503);
    }
    fs::write(&epoch, "2").unwrap();
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let revoke = |date: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND (offer_id,grant_id) IN
            (SELECT offer_id,grant_id FROM media_hls_sessions WHERE session_id=?)",rusqlite::params![date,SCOPE,SESSION]).unwrap(),1);
    };
    revoke(Some("2020-01-01T00:00:00+00:00"));
    for asset in ASSETS {
        let (status, _, body) = get(&next, asset, Some(&token)).await;
        assert_eq!(status, 404);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"detail":GRANT})
        );
    }
    revoke(None);
    let expires: String = index
        .query_row(
            "SELECT expires_at FROM media_hls_sessions WHERE session_id=?",
            [SESSION],
            |r| r.get(0),
        )
        .unwrap();
    let set_expiry = |at: &str| {
        assert_eq!(
            index
                .execute(
                    "UPDATE media_hls_sessions SET expires_at=? WHERE session_id=?",
                    [at, SESSION]
                )
                .unwrap(),
            1
        );
    };
    set_expiry("2020-01-01T00:00:00+00:00");
    let (status, _, body) = get(&next, ASSETS[2], Some(&token)).await;
    assert_eq!(status, 404);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"detail":MISSING})
    );
    set_expiry(&expires);
    let segment = root.join("hls").join(SESSION).join(ASSETS[2]);
    let original = fs::read(&segment).unwrap();
    let mut changed = original.clone();
    changed[0] ^= 1;
    fs::write(&segment, changed).unwrap();
    assert_eq!(get(&next, ASSETS[2], Some(&token)).await.0, 404);
    fs::write(segment, original).unwrap();
    for invalid in [
        "private.txt",
        "240p/segment_00001.ts",
        "240p/%2e%2e/master.m3u8",
    ] {
        assert_eq!(get(&next, invalid, Some(&token)).await.0, 404);
    }
    delivered(&next, &token).await;
    next.retire(false).await;
}
