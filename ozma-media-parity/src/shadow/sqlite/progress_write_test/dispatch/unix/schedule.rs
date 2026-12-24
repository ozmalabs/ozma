// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Launcher clock for the private compatibility VOD fixture.
use super::*;
use crate::jellyfin::mutations::{FixtureWriter, HlsFixture, NewSession};
use direct::mutations::{range, Peer};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

const CLOCK: &str = "private/clock.sock";
const CRASH: &str = "private/interrupt-expiry";
const OWNER: &str = "private/vod-owner";
pub(super) const INTERRUPT_STOP: &str = "private/interrupt-stop";

pub(super) fn run_id(worker: &Writer) -> Result<String, FaultError> {
    let denied = || FaultError::new(Fault::Conflict, "compatibility schedule unavailable");
    let (run, viewer): (String, String) =
        serde_json::from_slice(&fs::read(worker.root.join(OWNER)).map_err(|_| denied())?)
            .map_err(|_| denied())?;
    if viewer != "edge" {
        return Err(denied());
    }
    Ok(run)
}

pub(super) fn open(worker: &Writer, cx: &Cx) -> Result<HlsFixture, FaultError> {
    worker.verified(cx)?;
    HlsFixture::open_worker(&run_id(worker)?, "edge")
        .map_err(|_| FaultError::new(Fault::Conflict, "compatibility fixture unavailable"))
}

pub(super) async fn start(worker: &Writer, cx: &Cx) -> Result<(), FaultError> {
    let socket = worker.root.join(CLOCK);
    if !socket.exists() && !worker.root.join(OWNER).exists() {
        return Ok(());
    }
    let denied = || FaultError::new(Fault::Conflict, "compatibility recovery unavailable");
    let mut fixture = open(worker, cx)?;
    // Explicit stops have their own durable queue, independent of the clock.
    worker.verified(cx)?;
    fixture.recover().map_err(|_| denied())?;
    if !socket.exists() {
        return Ok(());
    }
    if worker.root.join(CRASH).exists() {
        fixture.before_unlink_for_test(|| std::process::exit(LOST));
    }
    let mut clock = UnixStream::connect(socket).await.map_err(|_| denied())?;
    let owner = worker.clone();
    let cx = cx.clone();
    // Share Drain/Unregister cancellation and join with the stream producers.
    // Never detach an in-flight SQLite transaction or unlink on cancellation.
    worker.streams.spawn(move |mut stop| async move {
        loop {
            let now = tokio::select! {
                biased;
                _ = stop.changed() => break,
                result = clock.read_i64() => match result {Ok(now) => now, Err(_) => return},
            };
            let answer = if owner.verified(&cx).is_err() {
                b'F'
            } else {
                match fixture.expiry_tick(now) {
                    Ok(0) => b'0',
                    Ok(1) => b'1',
                    _ => b'E',
                }
            };
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                result = clock.write_u8(answer) => if result.is_err() {return},
            }
        }
        drop(fixture);
        // Best-effort shutdown witness; retirement never waits for a reader.
        let _ = clock.try_write(b"S");
    });
    Ok(())
}

pub(super) fn seed(root: &Path, logout: bool) -> (Value, String, String) {
    let output = std::process::Command::new("python3")
        .args([
            "-IB",
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/shadow/sqlite/progress_write_test/dispatch/unix/schedule.py"
            ),
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(root)
        .stderr(std::process::Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success());
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    let field = |name: &str| data[name].as_str().unwrap();
    let identity = (field("run"), field("viewer"));
    let mut writer = FixtureWriter::open(&root.join("compat"), identity.0, identity.1).unwrap();
    let login = writer.issue_login(600).unwrap();
    let sibling = writer.issue_login(600).unwrap();
    let auth = rusqlite::Connection::open(root.join("compat/compat.sqlite")).unwrap();
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    for key in ["hls", "retained", "future"] {
        let token = if key == "future" { &sibling } else { &login };
        let play = writer
            .create_playback_session(
                token,
                NewSession {
                    item: field("item"),
                    offer: "offer",
                    grant: "grant",
                    device_id: "fixture",
                    device_name: "expiry",
                    duration_ticks: None,
                },
            )
            .unwrap();
        auth.execute(
            "INSERT INTO compat_session_hls(play_session_id,hls_session_id) VALUES(?,?)",
            [&play, field(key)],
        )
        .unwrap();
        assert_eq!(
            index
                .execute(
                    "UPDATE ozma_parity_packages SET play=? WHERE hls=?",
                    [&play, field(key)]
                )
                .unwrap(),
            1
        );
    }
    if logout {
        assert!(writer.revoke_login(&login).unwrap());
    }
    fs::write(root.join(OWNER), serde_json::to_vec(&identity).unwrap()).unwrap();
    (data, login, sibling)
}

fn state(root: &Path) -> (i64, i64, i64, i64) {
    stores::read(&root.join("index/native.sqlite"))
        .unwrap()
        .query_row(
            "SELECT next_tick,(SELECT count(*) FROM media_hls_sessions WHERE principal_scope='viewer:edge'),
         (SELECT count(*) FROM ozma_parity_packages WHERE retired=2),
         (SELECT count(*) FROM ozma_parity_packages WHERE retired=3)
         FROM ozma_parity_schedule WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

async fn tick(clock: &mut UnixStream, now: i64, expected: u8) {
    clock.write_i64(now).await.unwrap();
    assert_eq!(
        timeout(LIMIT, clock.read_u8()).await.unwrap().unwrap(),
        expected
    );
}

async fn retire(worker: &mut Generation, mut clock: UnixStream) {
    worker.retire(false).await;
    assert_eq!(clock.read_u8().await.unwrap(), b'S');
    assert_eq!(clock.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leased_ffmpeg_schedule_survives_restart_and_fences_stale_ticks() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut peer = Peer::new(&root);
    let (data, _, _) = seed(&root, true);
    let deadline = data["deadline"].as_i64().unwrap();
    let package = |name: &str| root.join("hls").join(data[name].as_str().unwrap());
    let mut due = [package("hls"), package("retained")];
    due.sort();
    let [first, second] = due;
    let future = package("future");
    let segment = "360p/segment_00000.ts";
    let bytes = fs::read(future.join(segment)).unwrap();
    assert_eq!(bytes.first(), Some(&0x47));
    assert_eq!(bytes.len() % 188, 0);
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let connect = || async { timeout(LIMIT, listener.accept()).await.unwrap().unwrap().0 };
    fs::write(root.join(CRASH), []).unwrap();
    let mut worker = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    let mut clock = connect().await;
    let url = peer
        .post(&worker, false, false, "alice", "alice", 200)
        .await
        .unwrap();
    range(&worker, &url, 206).await;
    let token = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    hls::delivered(&worker, &token).await;
    let session = url
        .split_once("PlaySessionId=")
        .unwrap()
        .1
        .split_once('&')
        .unwrap()
        .0;
    let check_sessions = || {
        let auth = stores::read(&root.join("compat/compat.sqlite")).unwrap();
        let counts: (i64,i64,i64) = auth.query_row(
            "SELECT count(*), count(b.hls_session_id),
             count(*) FILTER (WHERE s.session_id=? AND s.user_id='alice' AND s.state='created'
                AND s.offer_id='direct' AND s.grant_id='direct-grant' AND b.hls_session_id IS NULL)
             FROM compat_sessions s LEFT JOIN compat_session_hls b ON b.play_session_id=s.session_id",
            [session],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(counts, (4, 3, 1));
    };
    check_sessions();
    tick(&mut clock, deadline - 1, b'0').await;
    assert_eq!(state(&root), (deadline, 3, 0, 0));
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        tick(&mut clock, deadline, b'F').await;
        assert_eq!(state(&root), (deadline, 3, 0, 0));
        assert!(first.join(segment).is_file() && second.join(segment).is_file());
        fs::write(epoch, saved).unwrap();
    }
    // Removing the live attachment must roll back even the next_tick update.
    {
        let auth = rusqlite::Connection::open(root.join("compat/compat.sqlite")).unwrap();
        let id = first.file_name().unwrap().to_str().unwrap();
        let play: String = auth
            .query_row(
                "DELETE FROM compat_session_hls WHERE hls_session_id=? RETURNING play_session_id",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        tick(&mut clock, deadline, b'E').await;
        assert_eq!(state(&root), (deadline, 3, 0, 0));
        assert!(first.join(segment).is_file());
        auth.execute(
            "INSERT INTO compat_session_hls(play_session_id,hls_session_id) VALUES(?,?)",
            [&play, id],
        )
        .unwrap();
    }
    clock.write_i64(deadline).await.unwrap();
    worker.retire(true).await;
    assert_eq!(clock.read(&mut [0]).await.unwrap(), 0);
    assert_eq!(state(&root), (deadline + 1, 2, 1, 0));
    assert!(first.join(segment).is_file());
    fs::remove_file(root.join(CRASH)).unwrap();

    let mut replacement = Generation::with_profile(&root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    let mut clock = connect().await;
    // Pending unlinks bypass next_tick, but must still pass the lease fence.
    let epoch = root.join("hls").join(ozma_capability::leases::EPOCH_FILE);
    let saved = fs::read(&epoch).unwrap();
    fs::write(&epoch, "1").unwrap();
    tick(&mut clock, deadline, b'F').await;
    assert!(first.join(segment).is_file());
    fs::write(epoch, saved).unwrap();
    assert_eq!(state(&root), (deadline + 1, 2, 1, 0));
    tick(&mut clock, deadline, b'1').await;
    assert!(!first.exists() && second.join(segment).is_file());
    tick(&mut clock, deadline, b'0').await;
    range(&replacement, &url, 206).await;
    check_sessions();
    hls::delivered(&replacement, &token).await;
    retire(&mut replacement, clock).await;
    range(&replacement, &url, 503).await;
    assert_eq!(state(&root), (deadline + 1, 2, 0, 1));

    let mut next = Generation::with_profile(&root, 3, ErrorProfile::A4)
        .await
        .unwrap();
    let mut clock = connect().await;
    tick(&mut clock, deadline, b'0').await;
    tick(&mut clock, deadline + 1, b'1').await;
    range(&next, &url, 206).await;
    range(&next, &format!("/emby{url}"), 206).await;
    hls::delivered(&next, &token).await;
    retire(&mut next, clock).await;
    check_sessions();
    assert_eq!(state(&root), (deadline + 2, 1, 0, 2));
    assert!(!second.exists());
    assert!(fs::read(future.join(segment)).unwrap() == bytes);
    assert!(stores::valid(&root));
}
