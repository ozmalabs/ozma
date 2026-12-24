// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(unix)]

use ozma_media_parity::hls_jobs::{Failure, Grant, Job, Queue, State};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

const LIMIT: u64 = 16 << 20;

async fn reach(job: &Job, state: State) {
    let mut events = job.subscribe();
    let observed = *events
        .wait_for(|s| *s == state || matches!(s, State::Ready | State::Failed(_)))
        .await
        .unwrap();
    assert_eq!(observed, state);
}

fn only_source(root: &Path) {
    let files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["synthetic.mp4"]);
}

#[tokio::test]
async fn admission_and_cancellation() {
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
