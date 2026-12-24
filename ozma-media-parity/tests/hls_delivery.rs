// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(unix)]

#[path = "hls_delivery/loopback.rs"]
mod loopback;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SESSION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SCOPE: &str = "viewer:fixture-user-1";
const ASSET: &str = "HLS asset is unavailable";
const GRANT: &str = "HLS playback grant is unavailable";
const MISSING: &str = "HLS session is unavailable";

#[derive(Deserialize)]
struct Phase {
    root: PathBuf,
    phase: String,
    now: String,
    cases: Vec<Value>,
}

fn allowed(asset: &str) -> bool {
    if asset == "master.m3u8" {
        return true;
    }
    let Some((height, name)) = asset.split_once("p/") else {
        return false;
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (2..=4).contains(&height.len())
        && digits(height)
        && (name == "index.m3u8"
            || name
                .strip_prefix("segment_")
                .and_then(|s| s.strip_suffix(".ts"))
                .is_some_and(|n| n.len() == 5 && digits(n)))
}

// Fixture timestamps are all canonical UTC with identical fractional precision.
fn authorized(db: &Connection, now: &str) -> bool {
    db.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM media_hls_sessions s
           JOIN media_delivery_offers o USING (principal_scope,offer_id)
           JOIN media_offer_grants g USING (principal_scope,offer_id,grant_id)
           JOIN provider_media_items i ON i.principal_scope=s.principal_scope
             AND i.provider=json_extract(o.payload,'$.provider')
             AND i.provider_item_id=json_extract(o.payload,'$.provider_item_id')
           WHERE s.session_id=?1 AND s.principal_scope=?2 AND s.state='ready' AND s.expires_at>?3
             AND o.payload=s.offer_payload AND i.freshness='fresh'
             AND json_extract(o.payload,'$.principal_scope')=?2
             AND json_extract(o.payload,'$.readiness')='ready'
             AND json_extract(o.payload,'$.source_revision')=i.source_revision
             AND json_extract(o.payload,'$.verified_readiness_evidence.kind')='destination_readback'
             AND json_extract(o.payload,'$.verified_readiness_evidence.source_revision')=i.source_revision
             AND 'playback.read' IN (SELECT value FROM json_each(g.permissions))
             AND (g.valid_from IS NULL OR g.valid_from<=?3)
             AND (g.valid_until IS NULL OR g.valid_until>?3)
             AND (g.revoked_at IS NULL OR g.revoked_at>?3))",
        [SESSION, SCOPE, now], |row| row.get(0),
    ).unwrap()
}

// Walk one component at a time beneath the private fixture, refusing links
// even if a directory was replaced between validation and open.
fn open_asset(root: &Path, asset: &str) -> Result<File, &'static str> {
    let mut file = File::open(root).map_err(|_| ASSET)?;
    let mut parts = asset.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part).map_err(|_| ASSET)?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: both file and the NUL-terminated component outlive openat.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(ASSET);
        }
        // SAFETY: successful openat returned a new descriptor owned here.
        file = unsafe { File::from_raw_fd(fd) };
    }
    Ok(file)
}

fn deliver(
    db: &Connection,
    root: &Path,
    now: &str,
    asset: &str,
    on_block: impl FnMut(usize),
) -> Result<Vec<u8>, &'static str> {
    if !allowed(asset) {
        return Err(ASSET);
    }
    let stored: String = db
        .query_row(
            "SELECT package_root FROM media_hls_sessions WHERE session_id=? AND principal_scope=?
         AND state='ready' AND expires_at>?",
            [SESSION, SCOPE, now],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
        .ok_or(MISSING)?;
    let package = root.join("hls").join(SESSION);
    if Path::new(&stored) != package || package.canonicalize().map_err(|_| MISSING)? != package {
        return Err(MISSING);
    }
    read_package(root, &package, asset, || authorized(db, now), on_block)
}

fn read_package(
    root: &Path,
    package: &Path,
    asset: &str,
    current: impl Fn() -> bool,
    mut on_block: impl FnMut(usize),
) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    read_blocks(root, package, asset, current, |_, block| {
        body.extend_from_slice(block);
        on_block(block.len());
        Ok(())
    })?;
    Ok(body)
}

fn read_blocks(
    root: &Path,
    package: &Path,
    asset: &str,
    current: impl Fn() -> bool,
    mut emit: impl FnMut(usize, &[u8]) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if !allowed(asset) {
        return Err(ASSET);
    }
    if !current() {
        return Err(GRANT);
    }
    let target = package.join(asset);
    if target.parent().unwrap().canonicalize().map_err(|_| ASSET)? != target.parent().unwrap() {
        return Err("HLS asset is outside its session package");
    }
    let info = target.symlink_metadata().map_err(|_| ASSET)?;
    if !info.is_file() || info.mode() & 0o077 != 0 || info.len() == 0 || info.len() > 16 << 20 {
        return Err(ASSET);
    }
    if asset.ends_with(".m3u8") && info.len() > 1 << 20 {
        return Err("HLS playlist exceeds its size limit");
    }
    let relative = target
        .strip_prefix(root)
        .map_err(|_| ASSET)?
        .to_str()
        .ok_or(ASSET)?;
    if relative.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Err(ASSET);
    }
    let mut file = open_asset(root, relative)?;
    let stamp = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.nlink(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let validate = |file: &File| {
        let current = open_asset(root, relative)?.metadata().map_err(|_| ASSET)?;
        let opened = file.metadata().map_err(|_| ASSET)?;
        if info.nlink() != 1 || stamp(&current) != stamp(&info) || stamp(&opened) != stamp(&info) {
            return Err(ASSET);
        }
        Ok(())
    };
    let length = info.len() as usize;
    let mut buffer = vec![0; length.min(64 * 1024)];
    let mut remaining = length;
    while remaining > 0 {
        let n = remaining.min(buffer.len());
        let block = &mut buffer[..n];
        if asset.ends_with(".ts") && !current() {
            return Err(GRANT);
        }
        validate(&file)?;
        file.read_exact(block).map_err(|_| ASSET)?;
        validate(&file)?;
        if !current() {
            return Err(GRANT);
        }
        emit(length, block)?;
        remaining -= n;
    }
    validate(&file)?;
    if !current() {
        return Err(GRANT);
    }
    Ok(())
}

#[tokio::test]
async fn recovered_rust_package_obeys_delivery_revocation() {
    use ozma_media_parity::hls_jobs::{Grant, Queue};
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
    let current = || queue.published(&grant).is_ok();
    for asset in [
        "master.m3u8",
        "720p/index.m3u8",
        "720p/segment_00000.ts",
        "720p/segment_00001.ts",
    ] {
        let bytes = read_package(queue.directory(), package, asset, current, |_| {}).unwrap();
        assert_eq!(bytes, fs::read(package.join(asset)).unwrap());
    }
    let mut read = 0;
    let result = read_package(
        queue.directory(),
        package,
        "720p/segment_00000.ts",
        current,
        |n| {
            read += n;
            grant.revoke();
        },
    );
    assert_eq!(read, 65536);
    assert_eq!(result.unwrap_err(), GRANT);
    assert_eq!(
        read_package(queue.directory(), package, "master.m3u8", current, |_| {}).unwrap_err(),
        GRANT
    );
}

fn compare(db: &Connection, phase: &Phase, case: &Value) {
    let asset = case["asset"].as_str().unwrap();
    let (status, detail, mime, body) = match deliver(db, &phase.root, &phase.now, asset, |_| {}) {
        Ok(bytes) => {
            let mime = if asset.ends_with(".ts") {
                assert_eq!(bytes.len() % 188, 0);
                assert!(bytes.chunks(188).all(|packet| packet[0] == 0x47));
                "video/mp2t"
            } else {
                assert!(bytes.starts_with(b"#EXTM3U"));
                "application/vnd.apple.mpegurl"
            };
            (200, None, mime, bytes)
        }
        Err(reason) => (
            404,
            Some(reason),
            "application/json",
            json!({"detail":reason}).to_string().into_bytes(),
        ),
    };
    assert_eq!(
        status,
        if phase.phase == "ready" { 200 } else { 404 },
        "{} {asset}: {detail:?}",
        phase.phase
    );
    assert_eq!(
        case,
        &json!({
            "asset":asset, "status":status, "detail":detail, "mime":mime,
            "cache":(status == 200).then_some("private, no-store"),
            "sniff":(status == 200).then_some("nosniff"), "length":body.len(),
            "digest":format!("{:x}", Sha256::digest(body)),
        }),
        "{} {asset}",
        phase.phase
    );
}

#[test]
fn synthetic_hls_matches_controller_delivery() {
    let mut child = Command::new("python3")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["-IB", "scripts/hls_delivery_fixture.py"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut root = PathBuf::new();
    let mut assets = Vec::new();
    for name in [
        "ready",
        "unsafe",
        "grant-expired",
        "session-expired",
        "interrupt",
        "revoked",
    ] {
        let phase: Phase =
            serde_json::from_str(&lines.next().expect("fixture exited early").unwrap()).unwrap();
        assert_eq!(phase.phase, name);
        let paths: Vec<_> = phase
            .cases
            .iter()
            .map(|case| case["asset"].clone())
            .collect();
        match name {
            "ready" => {
                root = phase.root.clone();
                assert_eq!(root.canonicalize().unwrap(), root);
                assert_eq!(fs::metadata(&root).unwrap().mode() & 0o077, 0);
                assert_eq!(paths[0], "master.m3u8");
                assert!(paths[1].as_str().unwrap().ends_with("/index.m3u8"));
                assert!(
                    paths.len() >= 4
                        && paths[2..]
                            .iter()
                            .all(|p| p.as_str().unwrap().ends_with(".ts"))
                );
                assets = paths;
            }
            "unsafe" => assert_eq!(paths.len(), 7),
            "interrupt" => {
                assert_eq!(paths.len(), 1);
                assert!(assets[2..].contains(&paths[0]));
            }
            _ => assert_eq!(paths, assets),
        }
        assert_eq!(phase.root, root);
        let db = Connection::open_with_flags(
            root.join("index.sqlite"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        if name == "interrupt" {
            let asset = phase.cases[0]["asset"].as_str().unwrap();
            let file = root.join("hls").join(SESSION).join(asset);
            let dir = file.parent().unwrap();
            let backup = root.join("held");
            for mutation in ["replace", "symlink", "mode", "link"] {
                let mut blocks = 0;
                let result = deliver(&db, &root, &phase.now, asset, |_| {
                    blocks += 1;
                    assert_eq!(blocks, 1);
                    match mutation {
                        "replace" => {
                            fs::rename(&file, &backup).unwrap();
                            fs::copy(&backup, &file).unwrap();
                        }
                        "symlink" => {
                            fs::rename(dir, &backup).unwrap();
                            std::os::unix::fs::symlink(&backup, dir).unwrap();
                        }
                        "mode" => {
                            use std::os::unix::fs::PermissionsExt;
                            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
                        }
                        _ => fs::hard_link(&file, &backup).unwrap(),
                    }
                });
                assert_eq!(blocks, 1);
                assert_eq!(result.unwrap_err(), ASSET);
                match mutation {
                    "replace" => fs::rename(&backup, &file).unwrap(),
                    "symlink" => {
                        fs::remove_file(dir).unwrap();
                        fs::rename(&backup, dir).unwrap();
                    }
                    "mode" => {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
                    }
                    _ => fs::remove_file(&backup).unwrap(),
                }
            }
            let mut read = 0;
            let result = deliver(&db, &phase.root, &phase.now, asset, |len| {
                assert_eq!(read, 0, "read beyond revocation");
                read += len;
                writeln!(child.stdin.as_mut().unwrap(), "next").unwrap();
                assert_eq!(lines.next().unwrap().unwrap(), "revocation committed");
            });
            assert_eq!(read, 65536);
            assert_eq!(result.unwrap_err(), GRANT);
            continue;
        }
        for case in &phase.cases {
            compare(&db, &phase, case);
        }
        drop(db);
        writeln!(child.stdin.as_mut().unwrap(), "next").unwrap();
    }
    assert!(child.wait().unwrap().success());
    assert!(!root.exists());
}
