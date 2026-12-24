// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Launcher clock for the private compatibility VOD fixture.
use super::*;
use crate::jellyfin::mutations::{FixtureWriter, HlsFixture};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

const FIXTURE: &str = "hls/compat-vod";
const CLOCK: &str = "private/clock.sock";
const CRASH: &str = "private/interrupt-expiry";

pub(super) async fn start(worker: &Writer, cx: &Cx) -> Result<(), FaultError> {
    let socket = worker.root.join(CLOCK);
    if !socket.exists() {
        return Ok(());
    }
    let denied = || FaultError::new(Fault::Conflict, "compatibility schedule unavailable");
    let root = worker.root.join(FIXTURE);
    if root.canonicalize().map_err(|_| denied())? != root {
        return Err(denied());
    }
    let (run, viewer): (String, String) = serde_json::from_slice(
        &fs::read(worker.root.join("private/vod-owner")).map_err(|_| denied())?,
    )
    .map_err(|_| denied())?;
    worker.verified(cx)?;
    let mut fixture = HlsFixture::open(&root, &run, &viewer).map_err(|_| denied())?;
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
            let answer =
                if owner.verified(&cx).is_err() || !root.canonicalize().is_ok_and(|p| p == root) {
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

fn seed(root: &Path) -> Value {
    let dir = root.join(FIXTURE);
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let output = std::process::Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
            "hls-expiry",
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", &dir)
        .env("TMPDIR", &dir)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(output.status.success());
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    let field = |name: &str| data[name].as_str().unwrap();
    let identity = (field("run"), field("viewer"));
    let mut writer = FixtureWriter::open(&dir, identity.0, identity.1).unwrap();
    assert!(writer.revoke_login(field("login")).unwrap());
    fs::write(
        root.join("private/vod-owner"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    data
}

fn state(root: &Path) -> (i64, i64, i64, i64) {
    stores::read(&root.join(FIXTURE).join("catalog.sqlite"))
        .unwrap()
        .query_row(
            "SELECT next_tick,(SELECT count(*) FROM media_hls_sessions),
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
    let data = seed(&root);
    let deadline = data["deadline"].as_i64().unwrap();
    let package = |name: &str| {
        root.join(FIXTURE)
            .join("hls")
            .join(data[name].as_str().unwrap())
    };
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
    let mut worker = Generation::start(&root, 1).await;
    let mut clock = connect().await;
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
    clock.write_i64(deadline).await.unwrap();
    worker.retire(true).await;
    assert_eq!(clock.read(&mut [0]).await.unwrap(), 0);
    assert_eq!(state(&root), (deadline + 1, 2, 1, 0));
    assert!(first.join(segment).is_file());
    fs::remove_file(root.join(CRASH)).unwrap();

    let mut replacement = Generation::start(&root, 2).await;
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
    retire(&mut replacement, clock).await;
    assert_eq!(state(&root), (deadline + 1, 2, 0, 1));

    let mut next = Generation::start(&root, 3).await;
    let mut clock = connect().await;
    tick(&mut clock, deadline, b'0').await;
    tick(&mut clock, deadline + 1, b'1').await;
    retire(&mut next, clock).await;
    assert_eq!(state(&root), (deadline + 2, 1, 0, 2));
    assert!(!second.exists());
    assert!(fs::read(future.join(segment)).unwrap() == bytes);
    assert!(stores::valid(&root));
}
