use super::{
    crash::{kill_writer, python},
    *,
};
use ozma_media_parity::jellyfin::mutations::{FixtureWriter, HlsFixture};
use serde_json::Value;
use std::os::unix::fs::symlink;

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
