use super::*;
use ozma_media_parity::jellyfin::mutations::{
    Error, FixtureWriter, NewSession,
    SessionEvent::{Progress, Start, Stop},
};
use serde_json::{json, Value};

#[test]
fn playback_session_lifecycle() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-sessions-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut child = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
            "sessions",
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", &root.0)
        .env("TMPDIR", &root.0)
        .current_dir(&root.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut receive = || -> Value {
        serde_json::from_str(&lines.next().expect("session peer exited").unwrap()).unwrap()
    };
    let initial = receive();
    let field = |name: &str| initial[name].as_str().unwrap();
    let mut writer = FixtureWriter::open(&root.0, field("run"), field("viewer")).unwrap();
    let db = Connection::open(root.0.join("compat.sqlite")).unwrap();
    let item = field("item");
    let login = field("login");
    let device = "é".repeat(140);
    let spec = |duration_ticks| NewSession {
        item,
        offer: "offer",
        grant: "grant",
        device_id: &device,
        device_name: "screen",
        duration_ticks,
    };
    for duration in [-1, 100_000_000_000_001] {
        assert!(matches!(
            writer.create_playback_session(login, spec(Some(duration))),
            Err(Error::Invalid)
        ));
    }
    assert!(matches!(
        writer.create_playback_session(field("foreign"), spec(None)),
        Err(Error::Invalid)
    ));
    let id = writer
        .create_playback_session(login, spec(Some(100)))
        .unwrap();
    writeln!(input, "{}", json!({"id":id})).unwrap();
    assert_eq!(receive()["created"], true);
    let start = Start {
        position: Some(10),
        paused: Some(false),
    };
    let empty = Progress {
        position: None,
        paused: None,
    };
    for (token, session, movie) in [
        (field("foreign"), id.as_str(), item),
        (field("sibling"), &id, item),
        (login, field("other_session"), item),
        (login, &id, "wrong"),
        (login, "missing", item),
    ] {
        for event in [start, empty, Stop] {
            assert!(!writer.playback_event(token, session, movie, event).unwrap());
        }
    }
    for ticks in [-1, 100_000_000_000_001] {
        assert!(matches!(
            writer.playback_event(
                login,
                &id,
                item,
                Progress {
                    position: Some(ticks),
                    paused: None
                }
            ),
            Err(Error::Invalid)
        ));
    }
    for event in [
        start,
        start,
        Progress {
            position: Some(140),
            paused: Some(true),
        },
        Progress {
            position: None,
            paused: Some(false),
        },
        Progress {
            position: Some(4),
            paused: None,
        },
    ] {
        assert!(writer.playback_event(login, &id, item, event).unwrap());
        writeln!(input, "event").unwrap();
        assert_eq!(receive()["matched"], true);
    }
    assert_eq!(receive()["updated"], true);
    assert!(writer.playback_event(login, &id, item, empty).unwrap());
    assert!(writer.playback_event(login, &id, item, Stop).unwrap());
    for event in [Stop, start, empty] {
        assert!(!writer.playback_event(login, &id, item, event).unwrap());
    }
    let python = field("session");
    assert!(writer
        .playback_event(
            login,
            python,
            item,
            Progress {
                position: Some(123),
                paused: None
            }
        )
        .unwrap());
    writeln!(input, "stop").unwrap();
    let response = receive();
    let idle = response["idle"].as_str().unwrap();
    for event in [start, empty, Stop] {
        assert!(!writer.playback_event(login, idle, item, event).unwrap());
    }
    writeln!(input, "idle").unwrap();
    assert_eq!(receive()["revoked"], true);
    for event in [start, empty, Stop] {
        assert!(!writer.playback_event(login, python, item, event).unwrap());
    }
    assert!(matches!(
        writer.create_playback_session(login, spec(None)),
        Err(Error::Invalid)
    ));
    writeln!(input, "done").unwrap();
    assert_eq!(receive()["done"], true);
    assert!(child.wait().unwrap().success());

    // Fill the viewer's slots under another login. One foreign session is still active.
    let sibling = field("sibling");
    let mut ids = Vec::new();
    for _ in 0..32 {
        ids.push(writer.create_playback_session(sibling, spec(None)).unwrap());
    }
    assert!(matches!(
        writer.create_playback_session(sibling, spec(None)),
        Err(Error::Limit)
    ));
    db.execute(
        "UPDATE compat_sessions SET updated_at=1 WHERE session_id=?",
        [&ids[0]],
    )
    .unwrap();
    db.execute(
        "UPDATE compat_sessions SET stopped_at=1 WHERE session_id=?",
        [&id],
    )
    .unwrap();
    db.execute_batch("CREATE TRIGGER reject_session BEFORE INSERT ON compat_sessions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(matches!(
        writer.create_playback_session(sibling, spec(None)),
        Err(Error::Storage(_))
    ));
    let counts = || {
        db.query_row(
            "SELECT count(*),count(*) FILTER(WHERE state!='stopped'),
             count(*) FILTER(WHERE stopped_at=1) FROM compat_sessions WHERE user_id=?",
            [field("viewer")],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(counts(), (36, 32, 1));
    db.execute_batch("DROP TRIGGER reject_session").unwrap();
    let fresh = writer.create_playback_session(sibling, spec(None)).unwrap();
    assert_eq!(counts(), (36, 32, 0));
    assert!(!writer
        .playback_event(sibling, &ids[0], item, start)
        .unwrap());
    assert!(writer.playback_event(sibling, &fresh, item, start).unwrap());
    let barrier = std::sync::Barrier::new(2);
    let mut peer = FixtureWriter::open(&root.0, field("run"), field("viewer")).unwrap();
    let progress_won = std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            barrier.wait();
            peer.playback_event(
                sibling,
                &fresh,
                item,
                Progress {
                    position: Some(77),
                    paused: None,
                },
            )
            .unwrap()
        });
        barrier.wait();
        assert!(writer.playback_event(sibling, &fresh, item, Stop).unwrap());
        task.join().unwrap()
    });
    let final_position: i64 = db
        .query_row(
            "SELECT position_ticks FROM compat_sessions WHERE session_id=? AND state='stopped'",
            [&fresh],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(final_position, if progress_won { 77 } else { 10 });
    assert_eq!(counts(), (36, 31, 0));
    assert!(writer.revoke_login(sibling).unwrap());
    assert_eq!(counts(), (36, 0, 0));
    assert!(!writer
        .playback_event(sibling, &ids[1], item, empty)
        .unwrap());
    let expiring = writer.issue_login(60).unwrap();
    let expired = writer
        .create_playback_session(&expiring, spec(None))
        .unwrap();
    db.execute("UPDATE compat_tokens SET expires_at=1 WHERE token_hash=(SELECT token_hash FROM compat_sessions WHERE session_id=?)",[&expired]).unwrap();
    for event in [start, empty, Stop] {
        assert!(!writer
            .playback_event(&expiring, &expired, item, event)
            .unwrap());
    }
    assert_eq!(counts(), (37, 1, 0));
}
