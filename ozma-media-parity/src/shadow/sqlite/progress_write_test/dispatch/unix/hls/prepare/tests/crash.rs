// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use std::os::unix::process::ExitStatusExt;
mod initial;

pub(super) fn rows(db: &Connection, id: &str) -> (usize, usize, usize) {
    db.query_row(
        "SELECT (SELECT count(*) FROM fixture_hls_reservation WHERE session_id=?1),
        (SELECT count(*) FROM media_hls_sessions WHERE session_id=?1 AND state='ready'),
        (SELECT count(*) FROM fixture_hls_pins WHERE session_id=?1)",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}

pub(super) async fn kill_at(
    mut worker: Generation,
    db: &Connection,
    token: &str,
    point: &str,
) -> String {
    let path = worker.root.join(point);
    let listener = UnixListener::bind(&path).unwrap();
    let expected = if point != publication::COMMITTED {
        (1, 0, 0)
    } else {
        (0, 1, 1)
    };
    let kill = async {
        let (_gate, id, pid) = paused(&listener).await;
        assert_eq!(worker.child.id(), Some(pid));
        assert_eq!(rows(db, &id), expected);
        if matches!(point, publication::RENAMED | publication::COMMITTED) {
            assert!(inspect(&worker.root.join("hls").join(&id)).is_some());
        } else {
            assert!(!worker.root.join("hls").join(&id).exists());
        }
        worker.child.start_kill().unwrap();
        assert_eq!(
            worker.child.wait().await.unwrap().signal(),
            Some(libc::SIGKILL)
        );
        id
    };
    let ((status, _, body), id) =
        tokio::join!(exchange(&worker.router, POST, Some(token), "{}"), kill);
    assert_eq!(status, 504);
    contained(&body, Some(token));
    assert_eq!(rows(db, &id), expected);
    worker
        .host
        .fence_generation(&worker.manifest.id, worker.generation);
    for (_, name, _) in STORES {
        assert!(worker
            .table
            .holders(&ResourceKey::new(LeaseKind::Storage, name))
            .is_empty());
    }
    worker.listener.abort();
    fs::remove_file(path).unwrap();
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hls_publication_sigkill_across_unix_replacement() {
    timeout(Duration::from_secs(90), exercise_crash())
        .await
        .unwrap();
}

async fn exercise_crash() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let attempts = root.join("private/hls-attempts");
    fs::write(&attempts, []).unwrap();
    let hls = root.join("hls");
    let sibling = || {
        ASSETS.map(|asset| {
            let path = hls.join(SESSION).join(asset);
            (
                fs::metadata(&path).unwrap().ino(),
                Sha256::digest(fs::read(path).unwrap()),
            )
        })
    };
    let original = sibling();
    let unrelated = hls.join(".dddddddddddddddddddddddddddddddd.building");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), b"untouched").unwrap();
    let launch = async |n| {
        Generation::with_profile(&root, n, ErrorProfile::A4)
            .await
            .unwrap()
    };
    let first = launch(1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let lost = kill_at(first, &db, &write, publication::RENAMED).await;
    let orphan = hls.join(&lost);
    let seal = inspect(&orphan).unwrap();
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    // A stale predecessor must not reach the cleanup path.
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        assert!(Generation::activate(&root, 2).await.is_none());
        assert_eq!(rows(&db, &lost), (1, 0, 0));
        assert_eq!(inspect(&orphan).unwrap(), seal);
        fs::write(&epoch, saved).unwrap();
    }
    // A foreign entry or a byte-identical substitute must prevent even
    // partial cleanup. Restore the original inode before the next attempt.
    let extra = orphan.join("keep");
    fs::write(&extra, b"other").unwrap();
    assert!(Generation::activate(&root, 2).await.is_none());
    assert_eq!(fs::read(&extra).unwrap(), b"other");
    fs::remove_file(extra).unwrap();
    assert_eq!(inspect(&orphan).unwrap(), seal);
    let asset = orphan.join(ASSETS[0]);
    let saved = root.join("private/master.saved");
    fs::rename(&asset, &saved).unwrap();
    fs::copy(&saved, &asset).unwrap();
    assert!(Generation::activate(&root, 3).await.is_none());
    assert_eq!(inspect(&orphan).unwrap(), seal);
    assert_eq!(rows(&db, &lost), (1, 0, 0));
    fs::rename(saved, asset).unwrap();
    let segment = orphan.join(ASSETS[2]);
    let original_bytes = fs::read(&segment).unwrap();
    fs::write(&segment, b"different contents on the original inode").unwrap();
    assert!(Generation::activate(&root, 4).await.is_none());
    assert_eq!(rows(&db, &lost), (1, 0, 0));
    assert_eq!(
        fs::read(&segment).unwrap(),
        b"different contents on the original inode"
    );
    fs::write(segment, original_bytes).unwrap();
    assert_eq!(inspect(&orphan).unwrap(), seal);
    let second = launch(5).await;
    assert_eq!(rows(&db, &lost), (0, 0, 0));
    assert!(!orphan.exists());
    play(&second, &read, &lost, 404).await;
    delivered(&second, &read).await;
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    let ready = kill_at(second, &db, &write, publication::COMMITTED).await;
    assert_ne!(ready, lost);
    let package = hls.join(&ready);
    let inode = fs::metadata(&package).unwrap().ino();
    let sealed = inspect(&package).unwrap();
    let mut third = launch(6).await;
    assert_eq!(rows(&db, &ready), (0, 1, 1));
    assert_eq!(fs::read(&attempts).unwrap(), b"PP");
    play(&third, &read, &ready, 200).await;
    let master = format!("{HLS}{ready}/master.m3u8");
    assert_eq!(exchange(&third.router, &master, None, "").await.0, 401);
    assert_eq!(fs::read(&attempts).unwrap(), b"PP");
    let reuse = post_to(&third, Some(&write), r#"{"audio_stream_index":1}"#, 200).await;
    assert_eq!(reuse["session_id"], ready);
    assert_eq!(
        reuse,
        serde_json::from_slice::<Value>(&python(&root, Some(&ready))).unwrap()
    );
    assert_eq!(fs::read(&attempts).unwrap(), b"PPP");
    assert_eq!(fs::metadata(&package).unwrap().ino(), inode);
    assert_eq!(inspect(&package).unwrap(), sealed);
    assert_eq!(sibling(), original);
    assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"untouched");
    delivered(&third, &read).await;
    third.retire(false).await;
}
