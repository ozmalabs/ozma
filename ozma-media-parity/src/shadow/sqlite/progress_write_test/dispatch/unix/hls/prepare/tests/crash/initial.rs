// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use publication::initial::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initial_staging_sigkill_and_errors() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let attempts = root.join("private/hls-attempts");
    fs::write(&attempts, []).unwrap();
    let hls = root.join("hls");
    let stage = |id: &str| hls.join(format!(".{id}.building"));
    let sibling = || {
        ASSETS.map(|name| {
            let path = hls.join(SESSION).join(name);
            (
                fs::metadata(&path).unwrap().ino(),
                Sha256::digest(fs::read(path).unwrap()),
            )
        })
    };
    let original = sibling();
    let unrelated = stage("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), b"unrelated").unwrap();
    let launch = async |n| {
        Generation::with_profile(&root, n, ErrorProfile::A4)
            .await
            .unwrap()
    };
    let mut worker = launch(1).await;
    let write = worker.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let mut n = 1;
    for (i, point) in [
        INTENT,
        UNSTAMPED,
        DIRECTORY,
        UNLINKED,
        PARTIAL,
        BEFORE_SPAWN,
    ]
    .into_iter()
    .enumerate()
    {
        let id = kill_at(worker, &db, &write, point).await;
        let dir = stage(&id);
        n += 1;
        assert_eq!(dir.exists(), point != INTENT);
        if point == UNLINKED {
            assert!(dir.join("240p").is_dir());
            assert!(!dir.join(ASSETS[0]).exists());
        }
        if point == UNSTAMPED {
            // No durable inode yet: even this empty directory needs repair.
            assert!(Generation::activate(&root, n).await.is_none());
            assert_eq!(rows(&db, &id), (1, 0, 0));
            fs::remove_dir(&dir).unwrap();
            n += 1;
        }
        if point == PARTIAL {
            let master = dir.join(ASSETS[0]);
            assert_eq!(fs::read(&master).unwrap(), MASTER.as_bytes());
            assert!(!dir.join(ASSETS[1]).exists());
            let epoch = hls.join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            assert!(Generation::activate(&root, n).await.is_none());
            fs::write(epoch, saved).unwrap();
            let foreign = dir.join(ASSETS[1]);
            std::os::unix::fs::symlink(unrelated.join("keep"), &foreign).unwrap();
            assert!(Generation::activate(&root, n).await.is_none());
            n += 1;
            assert!(foreign.is_symlink());
            fs::remove_file(foreign).unwrap();
            let saved = root.join("private/owned");
            fs::rename(&master, &saved).unwrap();
            fs::copy(&saved, &master).unwrap();
            assert!(Generation::activate(&root, n).await.is_none());
            n += 1;
            assert_eq!(fs::read(&master).unwrap(), MASTER.as_bytes());
            fs::rename(saved, &master).unwrap();
            fs::write(&master, b"changed").unwrap();
            assert!(Generation::activate(&root, n).await.is_none());
            n += 1;
            assert_eq!(fs::read(&master).unwrap(), b"changed");
            assert_eq!(rows(&db, &id), (1, 0, 0));
            assert!(dir.join("240p").is_dir());
            fs::write(&master, MASTER).unwrap();
        }
        worker = launch(n).await;
        assert_eq!(rows(&db, &id), (0, 0, 0));
        assert!(!dir.exists());
        assert_eq!(fs::read(&attempts).unwrap(), vec![b'P'; i + 1]);
        assert_eq!(sibling(), original);
        assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"unrelated");
    }
    // A failed rendezvous returns through ordinary synchronous error cleanup.
    for point in [INTENT, DIRECTORY, PARTIAL, BEFORE_SPAWN] {
        let listener = UnixListener::bind(root.join(point)).unwrap();
        let fail = async {
            let (mut gate, id, _) = paused(&listener).await;
            assert_eq!(rows(&db, &id), (1, 0, 0));
            if point == BEFORE_SPAWN {
                assert!(stage(&id).join(CAPTION).is_file());
            }
            gate.write_u8(0).await.unwrap();
            id
        };
        let (_, id) = tokio::join!(
            post_to(&worker, Some(&write), r#"{"subtitle_stream_index":3}"#, 503),
            fail
        );
        assert_eq!(rows(&db, &id), (0, 0, 0));
        assert!(!stage(&id).exists());
        fs::remove_file(root.join(point)).unwrap();
    }
    // A directory that appears after the intent commit has no recorded owner.
    let listener = UnixListener::bind(root.join(INTENT)).unwrap();
    let collide = async {
        let (mut gate, id, _) = paused(&listener).await;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(stage(&id))
            .unwrap();
        gate.write_u8(1).await.unwrap();
        id
    };
    let (_, id) = tokio::join!(post_to(&worker, Some(&write), "{}", 503), collide);
    assert_eq!(rows(&db, &id), (1, 0, 0));
    fs::remove_dir(stage(&id)).unwrap();
    fs::remove_file(root.join(INTENT)).unwrap();
    // Real EEXIST at linkat: a name in the intended inventory alone never
    // authorizes removal, including a file with the exact expected bytes.
    let listener = UnixListener::bind(root.join(PARTIAL)).unwrap();
    let collide = async {
        let (mut gate, id, _) = paused(&listener).await;
        let foreign = stage(&id).join(ASSETS[1]);
        let mut f = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&foreign)
            .unwrap();
        f.write_all(INDEX.as_bytes()).unwrap();
        gate.write_u8(1).await.unwrap();
        (id, foreign)
    };
    let (_, (id, foreign)) = tokio::join!(post_to(&worker, Some(&write), "{}", 503), collide);
    assert_eq!(rows(&db, &id), (1, 0, 0));
    assert_eq!(fs::read(&foreign).unwrap(), INDEX.as_bytes());
    assert!(stage(&id).join(ASSETS[0]).is_file());
    fs::remove_file(foreign).unwrap();
    fs::remove_file(root.join(PARTIAL)).unwrap();
    let ready = post_to(&worker, Some(&write), "{}", 201).await;
    assert!(!stage(&id).exists());
    assert_eq!(rows(&db, &id), (0, 0, 0));
    play(&worker, &read, ready["session_id"].as_str().unwrap(), 200).await;
    assert_eq!(sibling(), original);
    assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"unrelated");
    worker.retire(false).await;
}
