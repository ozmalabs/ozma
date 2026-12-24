use super::{
    crash::{kill_writer, python},
    *,
};
use ozma_media_parity::jellyfin::mutations::{FixtureWriter, HlsFixture};
use serde_json::Value;
use std::os::unix::fs::symlink;

#[tokio::test]
async fn ffmpeg_logout_expiry_and_restart() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-vod-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut seed: Value = serde_json::from_slice(&python(&root.0, "hls-expiry", None)).unwrap();
    seed["operation"] = "hls-expire".into();
    let field = |k: &str| seed[k].as_str().unwrap();
    let open = || HlsFixture::open(&root.0, field("run"), field("viewer")).unwrap();
    let deadline = seed["deadline"].as_i64().unwrap();
    let base = root.0.join("hls");
    let mut due = [field("hls"), field("retained")];
    due.sort();
    let first = base.join(due[0]);
    let next = base.join(due[1]);
    let future = base.join(field("future"));
    let segment = "360p/segment_00000.ts";
    let expected = fs::read(future.join(segment)).unwrap();
    assert_eq!(expected.first(), Some(&0x47));
    assert_eq!(expected.len() % 188, 0);
    let mut writer = FixtureWriter::open(&root.0, field("run"), field("viewer")).unwrap();
    assert!(writer.revoke_login(field("login")).unwrap());
    drop(writer);
    assert_eq!(open().expiry_tick(deadline - 1).unwrap(), 0);
    assert!(first.join(segment).is_file() && next.join(segment).is_file());
    kill_writer(&root.0, &seed).await;
    let count = || {
        Connection::open(root.0.join("catalog.sqlite"))
            .unwrap()
            .query_row("SELECT count(*) FROM media_hls_sessions", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 2);
    assert!(first.join(segment).is_file());
    // A later index owner of the same path must prevent a stale retry.
    {
        let db = Connection::open(root.0.join("catalog.sqlite")).unwrap();
        let rebind = |path: &std::path::Path| {
            assert_eq!(
                db.execute(
                    "UPDATE media_hls_sessions SET package_root=? WHERE session_id=?",
                    [path.to_str().unwrap(), field("future")]
                )
                .unwrap(),
                1
            );
        };
        rebind(&first);
        assert!(open().expiry_tick(deadline).is_err());
        assert!(first.join(segment).is_file());
        rebind(&future);
    }
    let saved = root.0.join("saved");
    fs::rename(first.join("360p"), &saved).unwrap();
    symlink(future.join("360p"), first.join("360p")).unwrap();
    assert!(open().expiry_tick(deadline).is_err());
    fs::remove_file(first.join("360p")).unwrap();
    fs::rename(&saved, first.join("360p")).unwrap();
    let ts = first.join(segment);
    fs::rename(&ts, &saved).unwrap();
    symlink(future.join(segment), &ts).unwrap();
    assert!(open().expiry_tick(deadline).is_err());
    fs::remove_file(&ts).unwrap();
    fs::hard_link(&saved, &ts).unwrap();
    assert!(open().expiry_tick(deadline).is_err());
    fs::remove_file(&ts).unwrap();
    fs::rename(&saved, &ts).unwrap();
    fs::write(&ts, vec![0; expected.len()]).unwrap();
    assert!(open().expiry_tick(deadline).is_err());
    fs::write(&ts, &expected).unwrap();
    let extra = first.join("360p/segment_99999.ts");
    fs::write(&extra, b"unregistered").unwrap();
    assert!(open().expiry_tick(deadline).is_err());
    assert!(first.join("master.m3u8").is_file() && ts.is_file());
    fs::remove_file(extra).unwrap();
    // Model an interruption after one successful unlink.
    fs::remove_file(first.join("360p/segment_00001.ts")).unwrap();
    assert_eq!(open().expiry_tick(deadline).unwrap(), 1);
    assert!(!first.exists() && next.exists());
    assert_eq!(open().expiry_tick(deadline).unwrap(), 0);
    assert_eq!(open().expiry_tick(deadline - 1).unwrap(), 0);
    assert_eq!(count(), 2);
    assert_eq!(open().expiry_tick(deadline + 1).unwrap(), 1);
    assert!(!next.exists());
    assert_eq!(count(), 1);
    assert!(fs::read(future.join(segment)).unwrap() == expected);
    assert!(python(&root.0, "expiry-readback", Some(&seed)) == b"ok\n");
    assert!(open()
        .stop(field("sibling"), field("other"), field("item"))
        .unwrap());
    assert!(!future.exists());
    assert_eq!(open().expiry_tick(deadline + 600).unwrap(), 0);
    assert_eq!(count(), 0);
}

#[tokio::test]
async fn attached_hls_stop_logout_and_recovery() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-hls-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut seed: Value = serde_json::from_slice(&python(&root.0, "hls-seed", None)).unwrap();
    seed["operation"] = "hls-stop".into();
    let field = |k: &str| seed[k].as_str().unwrap();
    let open = || HlsFixture::open(&root.0, field("run"), field("viewer")).unwrap();
    let readback = |pending: bool, logout: bool| {
        let mut input = seed.clone();
        input["pending"] = pending.into();
        input["logout"] = logout.into();
        assert!(python(&root.0, "hls-readback", Some(&input)) == b"ok\n");
    };
    let (login, play, item) = (field("login"), field("play"), field("item"));
    let base = root.0.join("hls");
    let target = base.join(field("hls"));
    let retained = base.join(field("retained"));
    let sentinel = retained.join("master.m3u8");
    let original = fs::read(&sentinel).unwrap();
    {
        let mut fixture = open();
        assert!(!fixture.active_grant(play).unwrap());
        for bad in [field("foreign"), field("sibling"), "invalid"] {
            assert!(!fixture.stop(bad, play, item).unwrap());
        }
        assert!(!fixture.stop(login, play, "wrong").unwrap());
        let db = Connection::open(root.0.join("catalog.sqlite")).unwrap();
        let set_path = |p: &std::path::Path| {
            db.execute(
                "UPDATE media_hls_sessions SET package_root=? WHERE session_id=?",
                [p.to_str().unwrap(), field("hls")],
            )
            .unwrap();
        };
        set_path(&retained);
        assert!(fixture.stop(login, play, item).is_err());
        set_path(&target);
        let auth = Connection::open(root.0.join("compat.sqlite")).unwrap();
        let bind = |id: &str| {
            auth.execute(
                "UPDATE compat_session_hls SET hls_session_id=? WHERE play_session_id=?",
                [id, play],
            )
            .unwrap();
        };
        bind("../source");
        assert!(fixture.stop(login, play, item).is_err());
        bind(field("hls"));
        assert_eq!(fixture.recover().unwrap(), 0);
    }
    kill_writer(&root.0, &seed).await;
    readback(true, false);
    let master = target.join("master.m3u8");
    let saved = root.0.join("saved");
    fs::rename(&target, &saved).unwrap();
    symlink(&retained, &target).unwrap();
    assert!(open().recover().is_err());
    fs::remove_file(&target).unwrap();
    fs::rename(&saved, &target).unwrap();
    fs::rename(&master, &saved).unwrap();
    symlink(&sentinel, &master).unwrap();
    assert!(open().recover().is_err());
    fs::remove_file(&master).unwrap();
    fs::hard_link(&saved, &master).unwrap();
    assert!(open().recover().is_err());
    fs::remove_file(&master).unwrap();
    fs::rename(&saved, &master).unwrap();
    let extra = target.join("unrelated");
    fs::write(&extra, b"keep").unwrap();
    assert!(open().recover().is_err());
    assert!(master.is_file() && extra.is_file());
    fs::remove_file(extra).unwrap();
    assert_eq!(open().recover().unwrap(), 1);
    assert_eq!(open().recover().unwrap(), 0);
    assert!(!open().stop(login, play, item).unwrap());
    readback(false, false);
    let mut writer = FixtureWriter::open(&root.0, field("run"), field("viewer")).unwrap();
    assert!(writer.revoke_login(login).unwrap());
    assert!(!open().stop(login, field("keep"), item).unwrap());
    assert_eq!(open().recover().unwrap(), 0);
    readback(false, true);
    assert!(fs::read(sentinel).unwrap() == original);
}

#[test]
fn attached_hls_normal_stop() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-hls-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut seed: Value = serde_json::from_slice(&python(&root.0, "hls-seed", None)).unwrap();
    let field = |k: &str| seed[k].as_str().unwrap();
    let mut fixture = HlsFixture::open(&root.0, field("run"), field("viewer")).unwrap();
    assert!(fixture
        .stop(field("login"), field("play"), field("item"))
        .unwrap());
    assert_eq!(fixture.recover().unwrap(), 0);
    seed["pending"] = false.into();
    seed["logout"] = false.into();
    assert!(python(&root.0, "hls-readback", Some(&seed)) == b"ok\n");
}
