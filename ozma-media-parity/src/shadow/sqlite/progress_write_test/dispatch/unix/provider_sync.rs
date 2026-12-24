// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Private launcher ticks, never an HTTP sync endpoint.
use super::{Cx, Fault, FaultError, Writer};
use crate::shadow;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::{io::AsyncReadExt, net::UnixStream};
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/provider_sync/common.rs"
));
#[path = "../../../../../../tests/provider_sync/peer.rs"]
mod peer;
#[path = "../../../../../../tests/provider_sync/reader.rs"]
mod reader;
const ALICE_SCOPE: &str = "viewer:fixture-user-1";
const TMDB: &str = "Tmdb";
const CLOCK: &str = "private/provider.sock";
const INDEX: &str = "index/native.sqlite";

mod store {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/provider_sync/stage.rs"
    ));
    use rusqlite::OpenFlags;

    fn fence(owner: &Writer, cx: &Cx) -> Result<()> {
        owner
            .progress
            .get()
            .ok_or(InvalidQuery)?
            .check_files(INDEX)?;
        owner.verified(cx).map_err(|_| InvalidQuery)
    }

    pub(super) async fn tick(
        owner: &Writer,
        cx: &Cx,
        clock: &mut UnixStream,
        addr: SocketAddr,
        full: bool,
    ) -> Result<u8> {
        fence(owner, cx)?;
        let mut db = Connection::open_with_flags(
            INDEX,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "foreign_keys", true)?;
        let check = |db: &Connection| {
            fence(owner, cx)?;
            db.query_row(
                "SELECT 1 FROM ozma_parity_provider_sync WHERE scope=? AND port=?",
                params![ALICE_SCOPE, addr.port()],
                |_| Ok(()),
            )
        };
        check(&db)?;
        let since = since(&db, ALICE_SCOPE, full)?;
        let full = since.is_none();
        let mut stage = Stage {
            check: &check,
            run: "unix-provider",
            db: &mut db,
            scope: ALICE_SCOPE.into(),
        };
        // A fenced or cancelled writer leaves only private staging. The next
        // authorized tick may discard it, never publish or replay it.
        stage.write(|tx, scope, run| {
            tx.execute(
                "DELETE FROM media_scan_generations WHERE provider='jellyfin'
                 AND principal_scope=? AND generation_id=?",
                [scope, run],
            )
        })?;
        let result = reader::fetch(addr, Viewer::Alice, since, &mut stage).await;
        if owner.root.join("private/pause-publish").exists() {
            clock.write_u8(b'P').await.map_err(|_| InvalidQuery)?;
            if !matches!(
                timeout(super::super::LIMIT, clock.read_u8()).await,
                Ok(Ok(b'G'))
            ) {
                return Err(InvalidQuery);
            }
        }
        let summary = stage.finish(full, result)?;
        Ok(if summary.is_null() { b'E' } else { b'K' })
    }
}

pub(super) async fn start(owner: &Writer, cx: &Cx) -> Result<(), FaultError> {
    let path = owner.root.join(CLOCK);
    if !path.exists() {
        return Ok(());
    }
    let mut clock = UnixStream::connect(path)
        .await
        .map_err(|_| FaultError::new(Fault::Conflict, "provider clock unavailable"))?;
    let worker = owner.clone();
    let cx = cx.clone();
    owner.streams.spawn(move |mut stop| async move {
        let run = async {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, clock.read_u16().await?));
            loop {
                let full = match clock.read_u8().await? {
                    b'I' => false,
                    b'F' => true,
                    _ => return Ok::<_, std::io::Error>(()),
                };
                let status = store::tick(&worker, &cx, &mut clock, addr, full)
                    .await
                    .unwrap_or(b'X');
                clock.write_u8(status).await?;
            }
        };
        tokio::select! {biased; _=stop.changed()=>(), _=run=>return}
        let _ = clock.try_write(b"S");
    });
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_ticks_across_unix_replacement() {
    use super::{
        capture_fixture, exchange, progress_rows, workspace, Generation, Scope, PATH, STORES,
    };
    use peer::STEPS;
    use std::fs;
    use tokio::net::UnixListener;
    const PLAN: &[peer::Step] = &[
        STEPS[0], STEPS[2], STEPS[13], STEPS[2], STEPS[3], STEPS[0], STEPS[13],
    ];
    async fn command(clock: &mut UnixStream, cmd: u8, want: u8) {
        clock.write_u8(cmd).await.unwrap();
        assert_eq!(
            timeout(super::LIMIT, clock.read_u8())
                .await
                .unwrap()
                .unwrap(),
            want
        );
    }
    async fn read(worker: &Generation, position: Option<i64>) {
        let path =
            format!("{PATH}?work_id=movie:tmdb:101&edition_id=jellyfin:a&provider_item_id=a");
        for (id, status) in [("fixture-user-2", 403), ("fixture-user-1", 200)] {
            let token = worker.auth.issue(id, &[Scope::Read]);
            let (code, head, body) = exchange(&worker.router, &path, Some(&token), "").await;
            assert!(contained(&body) && contained(head.as_bytes()));
            assert_eq!(code, status);
            if code == 200 {
                let response: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(response["progress"]["position_ms"], 899);
                if let Some(ms) = position {
                    assert_eq!(response["provider_progress"]["position_ms"], ms);
                } else {
                    assert_eq!(response["provider_progress"], Value::Null);
                }
            }
        }
    }
    let peer = peer::Peer::scripted(PLAN).await;
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let db = rusqlite::Connection::open(root.join(INDEX)).unwrap();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    db.execute_batch(
        "CREATE TABLE ozma_parity_provider_sync(scope TEXT PRIMARY KEY,port INTEGER);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO ozma_parity_provider_sync VALUES(?,?)",
        rusqlite::params![ALICE_SCOPE, peer.addr.port()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO media_playback_progress(principal_scope,work_id,edition_id,position_ms,duration_ms,watched,updated_at)
         VALUES(?,'movie:tmdb:101','jellyfin:a',899,1000,0,?)",[ALICE_SCOPE,NOW],
    ).unwrap();
    let native = progress_rows(&db);
    let state = || {
        db.query_row(
            "SELECT cursor,state,snapshot_revision FROM media_sync_state
             WHERE provider='jellyfin' AND principal_scope=?",
            [ALICE_SCOPE],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap()
    };
    let launch = async |generation| {
        let worker = Generation::start(&root, generation).await;
        let (mut clock, _) = timeout(super::LIMIT, listener.accept())
            .await
            .unwrap()
            .unwrap();
        clock.write_u16(peer.addr.port()).await.unwrap();
        (worker, clock)
    };
    let (mut worker, mut clock) = launch(1).await;
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let prior = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        command(&mut clock, b'I', b'X').await;
        fs::write(epoch, prior).unwrap();
    }
    command(&mut clock, b'F', b'K').await;
    read(&worker, Some(321)).await;
    let initial = state();
    assert_eq!(initial.0, SAVED);
    let pause = root.join("private/pause-publish");
    fs::write(&pause, []).unwrap();
    command(&mut clock, b'I', b'P').await;
    let epoch = root.join("index").join(ozma_capability::leases::EPOCH_FILE);
    let prior = fs::read(&epoch).unwrap();
    fs::write(&epoch, "99").unwrap();
    command(&mut clock, b'G', b'X').await;
    fs::write(epoch, prior).unwrap();
    fs::remove_file(pause).unwrap();
    assert_eq!(state(), initial);
    read(&worker, Some(321)).await;
    // After the stalled second page arrives, generation two has nine GETs
    // remaining: delta (2), identity mismatch (1), full (3), timeout (3).
    let blocked = peer.witness(9);
    clock.write_u8(b'F').await.unwrap();
    timeout(super::LIMIT, blocked).await.unwrap().unwrap();
    worker.retire(false).await;
    assert_eq!(clock.read_u8().await.unwrap(), b'S');
    assert_eq!(state(), initial);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM media_scan_items WHERE generation_id='unix-provider'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let (mut worker, mut clock) = launch(2).await;
    read(&worker, Some(321)).await;
    command(&mut clock, b'I', b'K').await;
    assert_eq!(state().0, NOW);
    read(&worker, Some(876)).await;
    command(&mut clock, b'I', b'E').await;
    assert_eq!(state().1, "unavailable");
    read(&worker, None).await;
    command(&mut clock, b'I', b'K').await;
    read(&worker, Some(321)).await;
    command(&mut clock, b'F', b'E').await;
    read(&worker, None).await;
    assert_eq!(state().0, SAVED);
    worker.retire(false).await;
    assert_eq!(progress_rows(&db), native);
    assert_eq!(
        db.query_row("SELECT count(*) FROM media_scan_generations", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    peer.finish().await;
}
