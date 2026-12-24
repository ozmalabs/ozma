// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use std::{
    cell::RefCell,
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    process::Stdio,
    sync::mpsc::{channel, Receiver, Sender},
    thread,
    time::Duration,
};

const DEADLINE: Duration = Duration::from_secs(30);

fn cases(fixture: &Fixture) -> (&Case, &Case) {
    let find = |name: &str| fixture.cases.iter().find(|c| c.name == name).unwrap();
    (find("insert below threshold"), find("session at threshold"))
}

fn run(db: &mut Connection, case: &Case) -> Response {
    post(db, case.auth.as_ref(), &case.raw, &case.now)
}

fn success(db: &mut Connection, case: &Case) {
    let got = run(db, case);
    assert_eq!(got.status, 200);
    assert_eq!(got.body, case.body);
}

fn check(scratch: &Scratch, expected: &Value) {
    let db = scratch.open();
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    assert_eq!(&progress_rows(&db), expected);
}

// Only the thread running the selected POST participates in a checkpoint.
enum Pause {
    Writer(Sender<()>, Receiver<()>),
    Crash { after: bool, rows: Value },
}

thread_local! {
    static PAUSE: RefCell<Option<Pause>> = const { RefCell::new(None) };
    static CONTENDER: RefCell<Option<Sender<()>>> = const { RefCell::new(None) };
}

pub(super) fn before_commit(db: &Connection) {
    PAUSE.with_borrow(|pause| match pause {
        Some(Pause::Writer(start, blocked)) => {
            assert!(!db.is_autocommit());
            start.send(()).unwrap();
            blocked.recv_timeout(DEADLINE).unwrap();
        }
        Some(Pause::Crash { after, rows }) => {
            assert!(!db.is_autocommit());
            assert_eq!(&progress_rows(db), rows);
            if !after {
                // Force dirty pages out so reopening must recover the rollback journal.
                db.cache_flush().unwrap();
                hold("uncommitted");
            }
        }
        None => (),
    });
}

pub(super) fn after_commit(db: &Connection) {
    PAUSE.with_borrow(|pause| {
        if let Some(Pause::Crash { after: true, .. }) = pause {
            assert!(db.is_autocommit());
            hold("committed");
        }
    });
}

fn busy(count: i32) -> bool {
    CONTENDER.with_borrow_mut(|slot| {
        if let Some(blocked) = slot.take() {
            blocked.send(()).unwrap();
        }
    });
    thread::sleep(Duration::from_millis(1));
    count < 5000
}

fn revoke(tx: &Connection, now: &str) {
    assert_eq!(
        tx.execute(
            "UPDATE media_offer_grants SET revoked_at=? WHERE (principal_scope,grant_id) IN
         (SELECT principal_scope,grant_id FROM media_hls_sessions WHERE session_id=?)
         AND revoked_at IS NULL",
            params![now, "a".repeat(32)]
        )
        .unwrap(),
        1
    );
}

#[test]
fn revocation_and_post_serialize_in_both_orders() {
    let fixture = capture_fixture();
    let (direct, session) = cases(&fixture);
    for post_first in [false, true] {
        let (scratch, _) = seeded(&fixture);
        success(&mut scratch.open(), direct);
        check(&scratch, &direct.rows);
        let (start, ready) = channel();
        let (blocked, observed) = channel();
        thread::scope(|scope| {
            let mut second = scratch.open();
            scope.spawn(move || {
                ready.recv_timeout(DEADLINE).unwrap();
                CONTENDER.set(Some(blocked));
                second.busy_handler(Some(busy)).unwrap();
                if post_first {
                    let tx = second
                        .transaction_with_behavior(TransactionBehavior::Immediate)
                        .unwrap();
                    revoke(&tx, &session.now);
                    tx.commit().unwrap();
                } else {
                    denied(&mut second, session);
                }
            });
            let mut first = scratch.open();
            if post_first {
                PAUSE.set(Some(Pause::Writer(start, observed)));
                success(&mut first, session);
                PAUSE.set(None);
            } else {
                let tx = first
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .unwrap();
                revoke(&tx, &session.now);
                start.send(()).unwrap();
                observed.recv_timeout(DEADLINE).unwrap();
                tx.commit().unwrap();
            }
        });
        let expected = if post_first {
            &session.rows
        } else {
            &direct.rows
        };
        check(&scratch, expected);
        denied(&mut scratch.open(), session);
        let got = post(
            &mut scratch.open(),
            direct.auth.as_ref(),
            &direct.raw,
            &session.now,
        );
        assert_eq!(got.status, 404);
        assert_eq!(
            got.body,
            json!({"detail":"Active media offer is unavailable"})
        );
        check(&scratch, expected);
    }
}

fn denied(db: &mut Connection, session: &Case) {
    let got = run(db, session);
    assert_eq!(got.status, 403);
    assert_eq!(
        got.body,
        json!({"detail":"Playback grant is no longer active"})
    );
}

#[test]
fn deferred_commit_failure_rolls_back_progress_and_trigger() {
    let fixture = capture_fixture();
    let (direct, session) = cases(&fixture);
    let (scratch, _) = seeded(&fixture);
    success(&mut scratch.open(), direct);
    let mut db = scratch.open();
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
        CREATE TABLE missing(id INTEGER PRIMARY KEY);
        CREATE TABLE marker(id INTEGER REFERENCES missing(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_commit AFTER UPDATE ON media_playback_progress
        BEGIN INSERT INTO marker VALUES(1); END;",
    )
    .unwrap();
    let got = run(&mut db, session);
    assert_eq!(got.status, 500);
    assert_eq!(
        got.body,
        json!({"detail":"Playback progress commit failed"})
    );
    assert!(db.is_autocommit());
    drop(db);
    check(&scratch, &direct.rows);
    let db = scratch.open();
    assert_eq!(
        db.query_row("SELECT count(*) FROM marker", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.execute_batch("DROP TRIGGER fail_commit").unwrap();
    drop(db);
    success(&mut scratch.open(), session);
    check(&scratch, &session.rows);
}

fn hold(stage: &str) -> ! {
    println!("checkpoint:{stage}");
    std::io::stdout().flush().unwrap();
    thread::sleep(DEADLINE);
    panic!("missed SIGKILL");
}

// The child creates its own private file. It accepts only the checkpoint choice.
#[test]
#[ignore = "launched by sigkill_reopens_complete_rows"]
fn crash_child() {
    let (after, wal) = match std::env::var("OZMA_PROGRESS_CHECKPOINT").as_deref() {
        Ok("before") => (false, false),
        Ok("after") => (true, false),
        Ok("wal-before") => (false, true),
        Ok("wal-after") => (true, true),
        _ => panic!("missing checkpoint"),
    };
    let fixture = capture_fixture();
    let (direct, session) = cases(&fixture);
    let (scratch, nonce) = seeded(&fixture);
    let mut db = scratch.open();
    if wal {
        let mode: String = db
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    }
    success(&mut db, direct);
    check(&scratch, &direct.rows);
    assert_ne!(direct.rows, session.rows);
    println!("\nseed:{nonce}:{}", json!([direct.rows, session.rows]));
    PAUSE.set(Some(Pause::Crash {
        after,
        rows: session.rows.clone(),
    }));
    run(&mut db, session);
    panic!("POST missed checkpoint");
}

#[test]
fn sigkill_reopens_complete_rows() {
    for (phase, stage, index) in [
        ("before", "uncommitted", 0),
        ("after", "committed", 1),
        ("wal-before", "uncommitted", 0),
        ("wal-after", "committed", 1),
    ] {
        #[cfg(target_os = "linux")]
        let executable = "/proc/self/exe";
        #[cfg(not(target_os = "linux"))]
        let executable = std::env::current_exe().unwrap();
        let mut child = Command::new(executable)
            .args([
                "--ignored",
                "--exact",
                "shadow::sqlite::progress_write_test::recovery::crash_child",
                "--nocapture",
            ])
            .env("OZMA_PROGRESS_CHECKPOINT", phase)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map(Result::unwrap);
        let seed = lines
            .find_map(|s| s.strip_prefix("seed:").map(str::to_owned))
            .unwrap();
        let (nonce, rows) = seed.split_once(':').unwrap();
        let scratch = Scratch(scratch_path(child.id(), nonce.parse().unwrap()));
        let checkpoint = lines.next().unwrap();
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(9));
        assert_eq!(checkpoint, format!("checkpoint:{stage}"));
        let journal = scratch.0.join("native.sqlite-journal");
        assert_eq!(journal.exists(), phase == "before");
        let wal = scratch.0.join("native.sqlite-wal");
        if phase.starts_with("wal-") {
            assert!(wal.metadata().unwrap().len() > 32, "expected WAL frames");
        } else {
            assert!(!wal.exists());
        }
        let expected: [Value; 2] = serde_json::from_str(rows).unwrap();
        check(&scratch, &expected[index]);
        assert!(!journal.exists());
        // Reopen again after the recovering connection has closed.
        check(&scratch, &expected[index]);
    }
}
