// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(unix)]

use ozma_media_parity::hls_jobs::{Failure, Grant, Job, Queue, State};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

// Limit independent FFmpeg fixtures across test runtimes. Queue concurrency
// and production-style job deadlines remain under test inside each fixture.
static FIXTURES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

const LIMIT: u64 = 16 << 20;

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "private queue owner and discovery processes launched by the supervisor"]
async fn queue_owner_worker() {
    ozma_media_parity::hls_jobs::owner_loss::worker()
        .await
        .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn owner_loss_rediscovers_committed_bytes_and_rejects_tampering() {
    use ozma_media_parity::hls_jobs::owner_loss::{Authorization, Supervisor};
    let _slot = FIXTURES.acquire().await.unwrap();
    let mut supervisor = Supervisor::kill_owner().await.unwrap();
    let root = supervisor.directory().to_owned();
    let package = root.join(format!("{:032x}", 1));
    let stage = root.join(format!("{:032x}.building", 2));
    assert_eq!(reservations(&root), (1, 1));
    assert!(stage.join("master.m3u8").is_file());
    let source = root.join("synthetic.mp4");
    let original = fs::read(&source).unwrap();
    fs::write(&source, b"replacement").unwrap();
    assert_eq!(
        supervisor.discover(Authorization::Current).await,
        Err(Failure::InvalidMedia)
    );
    assert_eq!(reservations(&root), (1, 1));
    fs::write(&source, original).unwrap();
    let segment = package.join("720p/segment_00000.ts");
    let inode = fs::metadata(&segment).unwrap().ino();
    let mut bytes = fs::read(&segment).unwrap();
    for _ in 0..2 {
        assert_eq!(
            supervisor.discover(Authorization::Current).await.unwrap(),
            Some(inode)
        );
        assert_eq!(reservations(&root), (0, 1));
        assert!(!stage.exists());
        assert!(fs::read(&segment).unwrap() == bytes);
    }
    bytes[500] ^= 1;
    fs::write(&segment, bytes).unwrap();
    assert_eq!(
        supervisor.discover(Authorization::Current).await.unwrap(),
        None
    );
    only_source(&root);
    drop(supervisor);
    assert!(!root.exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn owner_loss_requires_external_unexpired_authorization() {
    use ozma_media_parity::hls_jobs::owner_loss::{Authorization, Supervisor};
    let _slot = FIXTURES.acquire().await.unwrap();
    for authorization in [Authorization::Expired, Authorization::Missing] {
        let mut supervisor = Supervisor::kill_owner().await.unwrap();
        assert_eq!(reservations(supervisor.directory()), (1, 1));
        assert_eq!(supervisor.discover(authorization).await.unwrap(), None);
        only_source(supervisor.directory());
        assert_eq!(
            supervisor.discover(Authorization::Current).await.unwrap(),
            None
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "child entry point invoked by the SIGKILL tests over a private socket"]
async fn publication_crash_worker() {
    ozma_media_parity::hls_jobs::publication_child()
        .await
        .unwrap();
    panic!("publisher returned without being killed");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sigkill_before_and_after_commit_recovers_only_durable_publication() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 1, LIMIT).await.unwrap();
    let root = queue.directory().to_owned();
    let source = root.join("synthetic.mp4");
    let original = fs::metadata(&source).unwrap().ino();
    let grant = Grant::issue();
    let grants = std::slice::from_ref(&grant);
    let restart = queue.kill_publisher(&grant, false).await.unwrap();
    let first = root.join(format!("{:032x}", 1));
    assert!(first.join("master.m3u8").is_file());
    assert!(root.join("reservations.sqlite-journal").is_file());
    // Reopen is the first SQLite access after SIGKILL.
    let queue = restart.reopen(grants).await.unwrap();
    assert!(matches!(queue.published(&grant), Err(Failure::Denied)));
    only_source(&root);
    let restart = queue.kill_publisher(&grant, true).await.unwrap();
    let second = root.join(format!("{:032x}", 2));
    let segment = second.join("720p/segment_00000.ts");
    let inode = fs::metadata(&segment).unwrap().ino();
    let bytes = fs::read(&segment).unwrap();
    let queue = restart.reopen(grants).await.unwrap();
    assert_eq!(reservations(&root), (0, 1));
    let job = queue.published(&grant).unwrap();
    assert_eq!(job.wait().await.unwrap(), second);
    assert!(job.same_job(&queue.submit(&grant).unwrap()));
    assert_eq!(fs::metadata(&source).unwrap().ino(), original);
    assert_eq!(fs::metadata(&segment).unwrap().ino(), inode);
    assert_eq!(fs::read(&segment).unwrap(), bytes);
    assert!(matches!(
        queue.published(&Grant::issue()),
        Err(Failure::Denied)
    ));
    grant.revoke();
    assert_eq!(job.wait().await, Err(Failure::Denied));
    drop(job);
    let queue = queue.interrupt().await.reopen(grants).await.unwrap();
    only_source(&root);
    drop(queue);
    assert!(!root.exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sigkill_committed_package_requires_current_parent_grant() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 1, LIMIT).await.unwrap();
    let grant = Grant::issue();
    let restart = queue.kill_publisher(&grant, true).await.unwrap();
    let newer = grant.advance_revision().unwrap();
    let queue = restart
        .reopen(&[grant.clone(), newer.clone()])
        .await
        .unwrap();
    for binding in [&grant, &newer] {
        assert!(matches!(queue.published(binding), Err(Failure::Denied)));
    }
    only_source(queue.directory());
    let restart = queue.kill_publisher(&newer, true).await.unwrap();
    newer.revoke();
    let queue = restart.reopen(std::slice::from_ref(&newer)).await.unwrap();
    assert!(matches!(queue.published(&newer), Err(Failure::Denied)));
    only_source(queue.directory());
}

async fn reach(job: &Job, state: State) {
    let mut events = job.subscribe();
    let observed = *events
        .wait_for(|s| *s == state || matches!(s, State::Ready | State::Failed(_)))
        .await
        .unwrap();
    assert_eq!(observed, state);
}

fn only_source(root: &Path) {
    assert_eq!(reservations(root), (0, 0));
    let files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != "reservations.sqlite")
        .collect();
    assert_eq!(files, ["synthetic.mp4"]);
}

fn reservations(root: &Path) -> (usize, usize) {
    let db = rusqlite::Connection::open_with_flags(
        root.join("reservations.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT count(*)-count(seal),count(seal) FROM reservations",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

#[tokio::test]
async fn restart_recovers_only_committed_packages_and_releases_capacity() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 3, LIMIT).await.unwrap();
    let root = queue.directory().to_owned();
    let grant = Grant::issue();
    let ready = queue.submit(&grant).unwrap();
    let package = ready.wait().await.unwrap().to_owned();
    let segment = package.join("720p/segment_00000.ts");
    let inode = fs::metadata(&segment).unwrap().ino();
    let abandoned = Grant::issue();
    let running = queue.submit(&abandoned).unwrap();
    reach(&running, State::Verifying).await;
    let pending = queue.submit(&Grant::issue()).unwrap();
    let restart = queue.interrupt().await;
    assert_eq!(running.wait().await, Err(Failure::Interrupted));
    assert_eq!(pending.wait().await, Err(Failure::Interrupted));
    assert_eq!(ready.wait().await, Err(Failure::Interrupted));
    drop((running, pending, ready));
    assert_eq!(reservations(&root), (2, 1));
    let stage = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "building"))
        .unwrap();
    assert!(stage.join("master.m3u8").is_file());
    let orphan = root.join(format!("{:032x}.building", 900));
    fs::create_dir(&orphan).unwrap();
    let unrelated = root.join("unrelated.building");
    fs::create_dir(&unrelated).unwrap();
    let queue = restart
        .reopen(&[grant.clone(), abandoned.clone()])
        .await
        .unwrap();
    assert_eq!(reservations(&root), (0, 1));
    assert!(!stage.exists());
    assert!(!orphan.exists());
    fs::remove_dir(unrelated).unwrap();
    assert!(matches!(queue.published(&abandoned), Err(Failure::Denied)));
    let recovered = queue.published(&grant).unwrap();
    assert_eq!(recovered.wait().await.unwrap(), package);
    assert!(recovered.same_job(&queue.submit(&grant).unwrap()));
    assert_eq!(fs::metadata(&segment).unwrap().ino(), inode);
    drop(recovered);

    // Simulate the rename-before-commit crash window using a second real job.
    let retry = queue.submit(&abandoned).unwrap();
    reach(&retry, State::Verifying).await;
    let restart = queue.interrupt().await;
    drop(retry);
    let stage = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "building"))
        .unwrap();
    let uncommitted = stage.with_extension("");
    fs::rename(stage, &uncommitted).unwrap();
    // Preserve file length and TS sync bytes while invalidating the stored digest.
    let mut bytes = fs::read(&segment).unwrap();
    bytes[500] ^= 1;
    fs::write(segment, bytes).unwrap();
    let queue = restart.reopen(&[grant.clone(), abandoned]).await.unwrap();
    assert!(!uncommitted.exists());
    assert!(matches!(queue.published(&grant), Err(Failure::Denied)));
    only_source(&root);
    drop(queue);
    assert!(!root.exists());
}

#[tokio::test]
async fn restart_rejects_revoked_and_superseded_bindings() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 2, LIMIT).await.unwrap();
    let revoked = Grant::issue();
    let stale = Grant::issue();
    for grant in [&revoked, &stale] {
        queue.submit(grant).unwrap().wait().await.unwrap();
    }
    assert_eq!(reservations(queue.directory()), (0, 2));
    let restart = queue.interrupt().await;
    revoked.revoke();
    let newer = stale.advance_revision().unwrap();
    let queue = restart
        .reopen(&[revoked.clone(), stale.clone(), newer.clone()])
        .await
        .unwrap();
    for grant in [&revoked, &stale, &newer] {
        assert!(matches!(queue.published(grant), Err(Failure::Denied)));
    }
    assert!(matches!(queue.submit(&revoked), Err(Failure::Denied)));
    assert!(matches!(queue.submit(&stale), Err(Failure::Denied)));
    only_source(queue.directory());
    let retry = queue.submit(&newer).unwrap();
    assert!(retry.cancel());
    assert_eq!(retry.wait().await, Err(Failure::Cancelled));
}

#[tokio::test]
async fn admission_and_cancellation() {
    let _slot = FIXTURES.acquire().await.unwrap();
    assert!(matches!(
        Queue::synthetic(2, 1, LIMIT).await,
        Err(Failure::InvalidLimits)
    ));
    let queue = Queue::synthetic(1, 2, LIMIT).await.unwrap();
    let grant = Grant::issue();
    let first = queue.submit(&grant).unwrap();
    reach(&first, State::Encoding).await;
    let second_grant = Grant::issue();
    let second = queue.submit(&second_grant).unwrap();
    assert!(!first.same_job(&second));
    assert!(first.same_job(&queue.submit(&grant.clone()).unwrap()));
    assert!(second.same_job(&queue.submit(&second_grant).unwrap()));
    assert!(matches!(queue.submit(&Grant::issue()), Err(Failure::Full)));
    assert_eq!(*second.subscribe().borrow(), State::Pending);
    assert!(second.cancel());
    assert_eq!(second.wait().await, Err(Failure::Cancelled));
    let retry = queue.submit(&second_grant).unwrap();
    assert!(!retry.same_job(&second));
    second_grant.revoke();
    assert!(first.cancel());
    assert_eq!(first.wait().await, Err(Failure::Cancelled));
    assert_eq!(retry.wait().await, Err(Failure::Denied));
    only_source(queue.directory());
}

#[tokio::test]
async fn grant_checked_after_encoding_before_rename() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 1, LIMIT).await.unwrap();
    let grant = Grant::issue();
    let job = queue.submit(&grant).unwrap();
    reach(&job, State::Verifying).await;
    let stage = fs::read_dir(queue.directory())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    assert_eq!(stage.extension().unwrap(), "building");
    assert!(stage.join("master.m3u8").is_file());
    assert!(!stage.with_extension("").exists());
    grant.revoke();
    assert_eq!(job.wait().await, Err(Failure::Denied));
    assert!(matches!(queue.submit(&grant), Err(Failure::Denied)));
    only_source(queue.directory());
}

#[tokio::test]
async fn oversized_output_is_removed() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 1, 1024).await.unwrap();
    let job = queue.submit(&Grant::issue()).unwrap();
    assert_eq!(job.wait().await, Err(Failure::TooLarge));
    only_source(queue.directory());
    fs::write(queue.directory().join("synthetic.mp4"), b"changed").unwrap();
    let changed = queue.submit(&Grant::issue()).unwrap();
    assert_eq!(changed.wait().await, Err(Failure::InvalidMedia));
    only_source(queue.directory());
}

// Both encoders consume the same disposable source; no user-supplied arguments.
const REFERENCE: &str = r#"
import hashlib, os, sys
from pathlib import Path
sys.path.insert(0, str(Path.cwd().parent))
from controller.media_hls import package_hls_vod
os.chdir(sys.stdin.readline().strip())
source = Path('synthetic.mp4').resolve()
package_hls_vod(source, expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
                source_revision='r1', staging_root=Path.cwd(), package_id='b'*32,
                maximum_variants=1, segment_seconds=2, maximum_output_bytes=16<<20,
                minimum_free_bytes=16<<20, timeout_seconds=60)
"#;

async fn reference(root: &Path) {
    use tokio::io::AsyncWriteExt;
    let mut child = Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["-IB", "-c", REFERENCE])
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(root.as_os_str().as_encoded_bytes())
        .await
        .unwrap();
    assert!(child.wait().await.unwrap().success());
}

async fn compare_playback(package: &Path, python: &Path, asset: &str) {
    let root = package.parent().unwrap();
    let output = Command::new("ffmpeg")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .current_dir(root)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(package.join(asset))
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(python.join(asset))
        .args([
            "-filter_complex",
            "[0:v:0][1:v:0]psnr=stats_file=frames.log:shortest=1[video]",
            "-map",
            "[video]",
            "-f",
            "null",
            "-",
            "-map",
            "0:a:0",
            "-map",
            "1:a:0",
            "-f",
            "streamhash",
            "-hash",
            "sha256",
            "-",
        ])
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hashes = String::from_utf8_lossy(&output.stdout);
    let audio: Vec<_> = hashes
        .lines()
        .map(|s| s.split_once(",a,SHA256=").unwrap().1)
        .collect();
    assert_eq!(audio.len(), 2);
    assert_eq!(audio[0], audio[1], "{asset}");
    let stats = fs::read_to_string(root.join("frames.log")).unwrap();
    assert_eq!(
        stats.lines().count(),
        if asset.ends_with(".ts") { 48 } else { 96 },
        "{asset}"
    );
    for line in stats.lines() {
        let psnr: f64 = line
            .split_whitespace()
            .find_map(|field| field.strip_prefix("psnr_avg:"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(psnr >= 30.0, "{asset}: {line}");
    }
}

#[tokio::test]
async fn published_package_matches_python_and_decodes() {
    let _slot = FIXTURES.acquire().await.unwrap();
    let queue = Queue::synthetic(1, 1, LIMIT).await.unwrap();
    let root = queue.directory().to_owned();
    let grant = Grant::issue();
    let job = queue.submit(&grant).unwrap();
    let package = job.wait().await.unwrap();
    assert!(job.same_job(&queue.submit(&grant).unwrap()));
    assert!(!job.cancel());
    assert!(!package.with_extension("building").exists());
    assert_eq!(fs::metadata(package).unwrap().mode() & 0o777, 0o700);
    reference(&root).await;
    let python = root.join("b".repeat(32));
    for name in [
        "master.m3u8",
        "720p/index.m3u8",
        "720p/segment_00000.ts",
        "720p/segment_00001.ts",
    ] {
        assert_eq!(
            fs::metadata(package.join(name)).unwrap().mode() & 0o777,
            0o600
        );
        if name.ends_with(".m3u8") {
            assert_eq!(
                fs::read(package.join(name)).unwrap(),
                fs::read(python.join(name)).unwrap()
            );
        }
        compare_playback(package, &python, name).await;
    }
    grant.revoke();
    assert_eq!(job.wait().await, Err(Failure::Denied));
    drop(queue);
    assert!(package.is_dir());
    drop(job);
    assert!(!root.exists());
}
