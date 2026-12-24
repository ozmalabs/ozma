// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded delivery of the inspected, single-variant test package.
use super::{
    stores::{ASSETS, SESSION},
    *,
};
use crate::shadow::{grant_allows_playback, placement_source_grant_is_active, ShadowViewerBinding};
use rusqlite::OptionalExtension;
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

fn authorize(root: &Path) -> rusqlite::Result<Result<(), &'static str>> {
    let mut db = stores::read(&root.join("index/native.sqlite"))?;
    let tx = db.transaction()?;
    let viewer = ShadowViewerBinding {
        principal_scope: SCOPE.into(),
        principal_user_id: "fixture-user-1".into(),
    };
    let live = crate::shadow::sqlite::authorization::load(&tx, &viewer)?;
    let package = root.join("hls").join(SESSION);
    let session = tx
        .query_row(
            "SELECT offer_id,grant_id,offer_payload,expires_at FROM media_hls_sessions
         WHERE session_id=? AND principal_scope=? AND state='ready' AND package_root=?",
            rusqlite::params![SESSION, SCOPE, package.to_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((id, grant, payload, expires)) = session else {
        return Ok(Err(MISSING));
    };
    if !chrono::DateTime::parse_from_rfc3339(&expires)
        .is_ok_and(|t| t.timestamp_millis() > live.now_ms)
    {
        return Ok(Err(MISSING));
    }
    // Existing HLS sessions retain their original offer and grant. A newly
    // selected grant for the same item must never substitute for that grant.
    let fingerprint = format!("{:x}", Sha256::digest(payload));
    let active = live.delivery_offers.iter().any(|o| {
        o.offer_id == id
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
                .any(|g| g.grant_id == grant && grant_allows_playback(g, o, SCOPE, live.now_ms))
    });
    Ok(if active { Ok(()) } else { Err(GRANT) })
}

// Open each allowlisted component relative to the preceding directory fd.
// The Unix harness already requires Linux /proc for the registry boot ID.
fn asset_bytes(root: &Path, cx: &Cx, asset: &str) -> Option<Vec<u8>> {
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
    let mut parts = [SESSION].into_iter().chain(asset.split('/')).peekable();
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
    if !meta.is_file() || meta.nlink() != 1 || !(1..=32768).contains(&meta.len()) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(meta.len() + 1).read_to_end(&mut bytes).ok()?;
    let pins: Value =
        serde_json::from_slice(&fs::read(root.join("private/hls-digests.json")).ok()?).ok()?;
    (bytes.len() as u64 == meta.len() && pins[asset] == format!("{:x}", Sha256::digest(&bytes)))
        .then_some(bytes)
}

pub(super) fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let auth = authenticated(&request);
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
    if session != SESSION {
        return error(404, MISSING);
    }
    if !ASSETS.contains(&asset) {
        return error(404, ASSET);
    }
    let check = || {
        worker.verified(cx).map_err(|_| STORAGE)?;
        authorize(&worker.root).map_err(|_| STORAGE)?
    };
    let denied = |detail| error(if detail == STORAGE { 503 } else { 404 }, detail);
    if let Err(detail) = check() {
        return denied(detail);
    }
    let Some(bytes) = asset_bytes(&worker.root, cx, asset) else {
        return error(404, ASSET);
    };
    if let Err(detail) = check() {
        return denied(detail);
    }
    let mime = if asset.ends_with(".ts") {
        "video/mp2t"
    } else {
        "application/vnd.apple.mpegurl"
    };
    HttpResponse::new(200, bytes)
        .header("content-type", mime)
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

async fn delivered(worker: &Generation, token: &str) {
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
