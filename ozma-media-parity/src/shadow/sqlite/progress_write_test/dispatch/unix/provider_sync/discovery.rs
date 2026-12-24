// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in source discovery on the worker's leased media index.
use super::super::{LIMIT, STORES};
use super::*;
use chrono::{DateTime, TimeDelta};
use rusqlite::{
    params, Connection, Error::InvalidQuery, OpenFlags, OptionalExtension, Result,
    TransactionBehavior,
};
use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/provider_sync/publisher.rs"
));
#[path = "../../../../../../../tests/provider_sync/source_peer.rs"]
mod source_peer;
pub(in super::super) const ENABLED: &str = "private/discover";
const INTERRUPT: &str = "private/interrupt-offer";

// Advance the synthetic clock from durable page completions. Refreshing the
// same item twice in a generation must issue distinct grant identities.
fn observed(db: &Connection) -> Result<DateTime<chrono::FixedOffset>> {
    let time: String = db.query_row(
        "SELECT coalesce((SELECT updated_at FROM media_offer_discovery_state
        WHERE principal_scope=?),?)",
        [ALICE_SCOPE, NOW],
        |r| r.get(0),
    )?;
    DateTime::parse_from_rfc3339(&time).map_err(|_| InvalidQuery)
}

pub(super) async fn publish(
    owner: &Writer,
    db: &mut Connection,
    addr: SocketAddr,
    check: &(dyn Fn(&Connection) -> Result<()> + Sync),
) -> Result<()> {
    let root = owner.root.join("sources");
    let info = root.symlink_metadata().map_err(|_| InvalidQuery)?;
    if !info.is_dir() || info.mode() & 0o777 != 0o700 {
        return Err(InvalidQuery);
    }
    let interrupt = || {
        if let Ok(dir) = fs::read_to_string(owner.root.join(INTERRUPT)) {
            if !STORES.iter().any(|s| s.2 == dir) {
                return Err(InvalidQuery);
            }
            fs::write(
                owner
                    .root
                    .join(dir)
                    .join(ozma_capability::leases::EPOCH_FILE),
                "99",
            )
            .map_err(|_| InvalidQuery)?;
        }
        Ok(())
    };
    let publisher = Publisher {
        root: &root,
        check,
        before_commit: &interrupt,
    };
    check(db)?;
    let now = observed(db)? + TimeDelta::seconds(1);
    let result = discover_page(db, &publisher, addr, Viewer::Alice, now, 2).await?;
    if !result.is_number() {
        return Err(InvalidQuery);
    }
    Ok(())
}

// Called only after normal progress authentication and viewer binding. Expose
// a small proof of the committed grant, never its ID, path or provider origin.
pub(in super::super) fn evidence(owner: &Writer, cx: &Cx, id: &str, query: &str) -> Result<Value> {
    store::fence(owner, cx)?;
    let db = Connection::open_with_flags(
        INDEX,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let at = observed(&db)?.to_rfc3339();
    let found = db.query_row(
        "SELECT o.work_id,p.source_revision,
        json_extract(o.payload,'$.verified_readiness_evidence.content_sha256'),
        json_extract(o.payload,'$.verified_readiness_evidence.destination_path_sha256')
        FROM media_delivery_offers o JOIN media_offer_grants g USING(principal_scope,offer_id)
        JOIN provider_media_items p ON p.principal_scope=o.principal_scope
        AND p.provider_item_id=json_extract(o.payload,'$.provider_item_id')
        WHERE p.principal_scope=?1 AND p.provider_item_id=?2 AND p.provider='jellyfin' AND p.freshness='fresh'
        AND json_extract(o.payload,'$.principal_scope')=p.principal_scope
        AND json_extract(o.payload,'$.offer_id')=o.offer_id AND json_extract(o.payload,'$.provider')='jellyfin'
        AND json_extract(o.payload,'$.work_id')=o.work_id AND o.work_id='movie:tmdb:'||json_extract(p.provider_ids,'$.Tmdb')
        AND json_extract(o.payload,'$.edition_id')='jellyfin:'||p.provider_item_id
        AND json_extract(o.payload,'$.verified_readiness_evidence.location_id')=
            (SELECT 'http://127.0.0.1:'||port FROM ozma_parity_provider_sync WHERE scope=?1)
        AND g.revoked_at IS NULL AND g.valid_from<=?3 AND g.valid_until>?3 AND json_extract(g.permissions,'$[0]')='playback.read'
        AND json_extract(o.payload,'$.readiness')='ready' AND json_extract(o.payload,'$.source_revision')=p.source_revision
        AND json_extract(o.payload,'$.verified_readiness_evidence.source_revision')=p.source_revision
        AND json_extract(o.payload,'$.verified_readiness_evidence.provider_item_id')=p.provider_item_id
        AND json_extract(o.payload,'$.verified_readiness_evidence.kind')='destination_readback'",
        params![ALICE_SCOPE,id,at],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?)),
    ).optional()?;
    let Some((work, revision, content, path)) = found else {
        return Ok(Value::Null);
    };
    if query != format!("work_id={work}&edition_id=jellyfin:{id}&provider_item_id={id}")
        || ![&content, &path, &revision]
            .iter()
            .all(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Ok(Value::Null);
    }
    Ok(json!({"revision":revision,"content":content,"path_hash":path}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_publication_is_fenced_across_worker_replacement() {
    use super::super::{capture_fixture, progress_rows, workspace};
    use source_peer::Case::{Link, Outside, Ready};
    use std::os::unix::fs::DirBuilderExt;
    use tokio::net::UnixListener;
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let private = root.join("sources");
    fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
    let status = tokio::process::Command::new("python3")
        .args([
            "-IB",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/provider_sync_fixture.py"
            ),
            "worker-media",
        ])
        .current_dir(&private)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let status = timeout(LIMIT, status.wait_with_output())
        .await
        .unwrap()
        .unwrap()
        .status;
    assert!(status.success());
    fs::copy(private.join("media/movie.mp4"), private.join("outside.mp4")).unwrap();
    std::os::unix::fs::symlink(private.join("outside.mp4"), private.join("media/link.mp4"))
        .unwrap();
    fs::write(root.join(ENABLED), []).unwrap();
    let mut requests = Vec::new();
    // Full catalog, then unchanged deltas. Each failed commit stops at c.
    for (i, page) in ["ab", "c", "c", "c", "c", "cd", "ab", ""]
        .into_iter()
        .enumerate()
    {
        requests.push((0, 'a', Ready));
        if i == 0 {
            requests.extend(
                "abcd"
                    .chars()
                    .enumerate()
                    .map(|(n, key)| (10 + n, key, Ready)),
            );
        } else {
            requests.push((if page.is_empty() { 15 } else { 14 }, 'a', Ready));
        }
        if !page.is_empty() {
            requests.push((0, 'a', Ready));
        }
        for key in page.chars() {
            if i == 6 {
                requests.extend((1..=2).map(|n| (n, key, if key == 'a' { Outside } else { Link })));
            } else {
                requests.extend((1..=9).map(|n| (n, key, Ready)));
            }
        }
    }
    let peer = source_peer::Peer::launch(private.clone(), Viewer::Alice, requests, true).await;
    let db = seed(&root, peer.addr);
    let native = progress_rows(&db);
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let launch = async |generation| {
        let worker = Generation::start(&root, generation).await;
        let (mut clock, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        clock.write_u16(peer.addr.port()).await.unwrap();
        (worker, clock)
    };
    let state = || {
        db.query_row("SELECT after_provider_item_id,catalog_revision,
        (SELECT count(*) FROM media_delivery_offers WHERE principal_scope=?1 AND offer_id LIKE 'jellyfin:%'),
        (SELECT count(*) FROM media_offer_grants WHERE principal_scope=?1 AND grant_id LIKE 'jellyfin-viewer:%')
        FROM media_offer_discovery_state WHERE principal_scope=?1",[ALICE_SCOPE],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,i64>(1)?,r.get::<_,usize>(2)?,r.get::<_,usize>(3)?))).unwrap()
    };
    async fn tick(clock: &mut UnixStream, cmd: u8, want: u8) {
        clock.write_u8(cmd).await.unwrap();
        assert_eq!(
            timeout(LIMIT, clock.read_u8()).await.unwrap().unwrap(),
            want
        );
    }
    let read = async |worker: &Generation, key: char, ready: bool| {
        let id = key.to_string().repeat(32);
        let tmdb = 101 + key as u32 - 'a' as u32;
        let path = format!(
            "{PATH}?work_id=movie:tmdb:{tmdb}&edition_id=jellyfin:{id}&provider_item_id={id}"
        );
        for (user, status) in [
            (None, 401),
            (Some("fixture-user-2"), 403),
            (Some("fixture-user-1"), 200),
        ] {
            let token = user.map(|id| worker.auth.issue(id, &[Scope::Read]));
            let (code, head, body) = exchange(&worker.router, &path, token.as_deref(), "").await;
            assert_eq!(code, status);
            assert!(contained(head.as_bytes()) && contained(&body));
            let response: Value = serde_json::from_slice(&body).unwrap();
            if code != 200 {
                assert!(response.get("source_evidence").is_none());
                continue;
            }
            if !ready {
                assert_eq!(response.get("source_evidence"), Some(&Value::Null));
                continue;
            }
            let file = private.join("media").join(if key == 'a' {
                "movie.mp4".into()
            } else {
                format!("{key}.mp4")
            });
            let proof = &response["source_evidence"];
            assert_eq!(proof.as_object().unwrap().len(), 3);
            assert_eq!(proof["content"], digest(&fs::read(&file).unwrap()));
            assert_eq!(
                proof["path_hash"],
                digest(file.as_os_str().as_encoded_bytes())
            );
            assert_eq!(response["provider_progress"]["position_ms"], 321);
            assert_eq!(proof["revision"],db.query_row("SELECT source_revision FROM provider_media_items WHERE principal_scope=? AND provider_item_id=?",[ALICE_SCOPE,&id],|r|r.get::<_,String>(0)).unwrap());
        }
    };
    let (mut first, mut clock) = launch(1).await;
    tick(&mut clock, b'F', b'K').await;
    let initial = state();
    assert_eq!(initial.0, Some("b".repeat(32)));
    assert_eq!((initial.2, initial.3), (2, 2));
    read(&first, 'a', true).await;
    read(&first, 'c', false).await;
    first.retire(false).await;
    let (mut second, mut clock) = launch(2).await;
    read(&second, 'b', true).await;
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let prior = fs::read(&epoch).unwrap();
        fs::write(root.join(INTERRUPT), dir).unwrap();
        tick(&mut clock, b'I', b'X').await;
        assert_eq!(fs::read(&epoch).unwrap(), b"99");
        fs::remove_file(root.join(INTERRUPT)).unwrap();
        fs::write(epoch, prior).unwrap();
        assert_eq!(state(), initial);
        read(&second, 'c', false).await;
    }
    tick(&mut clock, b'I', b'K').await;
    assert_eq!(state(), (None, initial.1, 4, 4));
    for key in "abcd".chars() {
        read(&second, key, true).await;
    }
    tick(&mut clock, b'I', b'K').await;
    read(&second, 'a', false).await;
    read(&second, 'b', false).await;
    read(&second, 'd', true).await;
    tick(&mut clock, b'I', b'E').await;
    assert_eq!(state(), (initial.0, initial.1, 4, 4));
    read(&second, 'd', false).await;
    second.retire(false).await;
    peer.check(1);
    assert_eq!(native, progress_rows(&db));
}
