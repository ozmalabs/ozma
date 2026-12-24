use super::*;
use ozma_media_parity::jellyfin::mutations::{Error, FixtureWriter};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value))
}

#[test]
fn compatibility_mutations_cross_runtime() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-write-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut child = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
            "mutations",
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
        serde_json::from_str(&lines.next().expect("compatibility peer exited").unwrap()).unwrap()
    };
    let initial = receive();
    let field = |name: &str| initial[name].as_str().unwrap();
    let viewer = field("viewer");
    let run = field("run");
    let item = field("item");
    let login = field("login");
    let ticket = field("ticket");
    let users = vec![viewer.to_string(), field("other").to_string()];
    let catalog = Catalog {
        viewer,
        scope: "viewer:edge",
        users: &users,
    };
    let db = root.0.join("compat.sqlite");
    let conn = Connection::open(&db).unwrap();
    let check = |token: Option<&str>, ticket: Option<&str>| {
        let headers = token.map(|s| ("x-emby-token".into(), s.to_string()));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        authorize(
            &db,
            &catalog,
            &format!("/Videos/{item}/stream"),
            ticket,
            headers.as_slice(),
            now,
        )
        .unwrap()
    };
    assert!(FixtureWriter::open(&root.0, run, field("other")).is_err());
    assert!(FixtureWriter::open(&root.0, &"0".repeat(64), viewer).is_err());
    let mut writer = FixtureWriter::open(&root.0, run, viewer).unwrap();
    assert_eq!(check(Some(login), None), Decision::Login);
    assert!(matches!(check(None, Some(ticket)), Decision::Ticket { .. }));
    assert!(!writer.revoke_login(field("foreign")).unwrap());
    for token in [field("foreign"), "invalid", ticket] {
        assert!(matches!(
            writer.issue_ticket(token, item, "offer", "grant", 300),
            Err(Error::Invalid)
        ));
    }
    for ttl in [59, 14401] {
        assert!(matches!(
            writer.issue_ticket(login, item, "offer", "grant", ttl),
            Err(Error::Invalid)
        ));
    }
    for ttl in [59, 2592001] {
        assert!(matches!(writer.issue_login(ttl), Err(Error::Invalid)));
    }
    let rust = writer.issue_login(43200).unwrap();
    let rust_ticket = writer
        .issue_ticket(&rust, item, "offer", "grant", 300)
        .unwrap();
    let cross = writer
        .issue_ticket(login, item, "offer", "grant", 300)
        .unwrap();
    for secret in [&rust, &rust_ticket, &cross] {
        assert!(
            secret.len() == 43
                && secret
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        );
    }
    let stored:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM compat_tokens a JOIN compat_stream_tickets t USING(token_hash)
        WHERE a.token_hash=? AND t.ticket_hash=? AND a.expires_at BETWEEN unixepoch()+43190 AND unixepoch()+43200
        AND t.expires_at BETWEEN unixepoch()+290 AND unixepoch()+300)",[hash(&rust),hash(&rust_ticket)],|r|r.get(0)).unwrap();
    assert!(stored);
    writeln!(
        input,
        "{}",
        json!({"login":rust,"ticket":rust_ticket,"cross":cross})
    )
    .unwrap();
    let reply = receive();
    let python_cross = reply["cross"].as_str().unwrap();
    assert_eq!(check(None, Some(&rust_ticket)), Decision::Unauthorized);
    assert!(matches!(
        check(None, Some(python_cross)),
        Decision::Ticket { .. }
    ));
    assert!(writer.revoke_ticket(ticket).unwrap());
    assert!(!writer.revoke_ticket(ticket).unwrap());

    // Failure in the final update must restore the parent and all child tickets.
    conn.execute_batch("CREATE TRIGGER reject_stop BEFORE UPDATE ON compat_sessions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(matches!(writer.revoke_login(login), Err(Error::Storage(_))));
    conn.execute_batch("DROP TRIGGER reject_stop").unwrap();
    writeln!(input, "rollback").unwrap();
    assert_eq!(receive()["rolled_back"], true);
    assert!(writer.revoke_login(login).unwrap());
    assert!(!writer.revoke_login(login).unwrap());
    assert!(matches!(
        writer.issue_ticket(login, item, "offer", "grant", 300),
        Err(Error::Invalid)
    ));
    writeln!(input, "revoked").unwrap();
    assert_eq!(receive()["revoked"], true);
    assert!(child.wait().unwrap().success());
    assert_eq!(check(Some(&rust), None), Decision::Unauthorized);
    assert_eq!(check(None, Some(python_cross)), Decision::Unauthorized);
    assert_eq!(check(Some(field("foreign")), None), Decision::Forbidden);
    let remaining: i64 = conn
        .query_row("SELECT count(*) FROM compat_stream_tickets", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);
    limits_and_rollback(
        &conn,
        &mut writer,
        viewer,
        item,
        field("other"),
        field("foreign"),
    );
    // One active ticket remains. Leave precisely one per-viewer slot free.
    conn.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<254)
        INSERT INTO compat_stream_tickets SELECT printf('%064x',i),token_hash,user_id,item_id,offer_id,grant_id,expires_at,NULL
        FROM n CROSS JOIN compat_stream_tickets WHERE revoked_at IS NULL", []).unwrap();
    // Release one of the synthetic login slots populated by the limit test.
    assert_eq!(
        conn.execute(
            "DELETE FROM compat_tokens WHERE token_hash=printf('%064x',1)",
            []
        )
        .unwrap(),
        1
    );
    {
        let barrier = std::sync::Barrier::new(8);
        let writers: Vec<_> = (0..8)
            .map(|_| FixtureWriter::open(&root.0, run, viewer).unwrap())
            .collect();
        let token = writer.issue_login(300).unwrap();
        let winners = std::thread::scope(|scope| {
            let attempts: Vec<_> = writers
                .into_iter()
                .map(|mut peer| {
                    let barrier = &barrier;
                    let token = &token;
                    scope.spawn(move || {
                        barrier.wait();
                        match peer.issue_ticket(token, item, "offer", "grant", 300) {
                            Ok(ticket) => Some(ticket),
                            Err(Error::Limit) => None,
                            Err(_) => panic!("unexpected ticket failure"),
                        }
                    })
                })
                .collect();
            attempts
                .into_iter()
                .filter_map(|task| task.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(winners.len(), 1);
        assert!(matches!(
            check(None, Some(&winners[0])),
            Decision::Ticket { .. }
        ));
        assert!(writer.revoke_ticket(&winners[0]).unwrap());
        let mut peer = FixtureWriter::open(&root.0, run, viewer).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let task = scope.spawn(|| {
                start.wait();
                peer.issue_ticket(&token, item, "offer", "grant", 300)
            });
            start.wait();
            assert!(writer.revoke_login(&token).unwrap());
            match task.join().unwrap() {
                Ok(ticket) => assert_eq!(check(None, Some(&ticket)), Decision::Unauthorized),
                Err(Error::Invalid) => (),
                Err(_) => panic!("unexpected revocation race outcome"),
            }
        });
        let children: i64 = conn
            .query_row(
                "SELECT count(*) FROM compat_stream_tickets WHERE token_hash=?",
                [hash(&token)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(children, 0);
    }
    conn.execute_batch("DROP TABLE ozma_parity_authenticated_fixture")
        .unwrap();
    assert!(matches!(writer.issue_login(60), Err(Error::Unmarked)));
    assert!(matches!(
        FixtureWriter::open(&root.0, run, viewer),
        Err(Error::Unmarked)
    ));
}

fn limits_and_rollback(
    db: &Connection,
    writer: &mut FixtureWriter,
    viewer: &str,
    item: &str,
    other: &str,
    foreign: &str,
) {
    // A rejected insert rolls back the preceding expired/revoked row cleanup.
    db.execute_batch("CREATE TRIGGER reject_login BEFORE INSERT ON compat_tokens BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(matches!(writer.issue_login(60), Err(Error::Storage(_))));
    let revoked: i64 = db
        .query_row(
            "SELECT count(*) FROM compat_tokens WHERE revoked_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(revoked, 2);
    db.execute_batch("DROP TRIGGER reject_login").unwrap();
    let token = writer.issue_login(2592000).unwrap();
    db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<63)
        INSERT INTO compat_tokens SELECT printf('%064x',i),?,unixepoch()+600,NULL FROM n",
        [viewer],
    )
    .unwrap();
    assert!(matches!(writer.issue_login(60), Err(Error::Limit)));
    let old = writer
        .issue_ticket(&token, item, "offer", "grant", 60)
        .unwrap();
    assert!(writer.revoke_ticket(&old).unwrap());
    db.execute_batch("CREATE TRIGGER reject_ticket BEFORE INSERT ON compat_stream_tickets BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(matches!(
        writer.issue_ticket(&token, item, "offer", "grant", 300),
        Err(Error::Storage(_))
    ));
    let revoked: i64 = db
        .query_row(
            "SELECT count(*) FROM compat_stream_tickets WHERE revoked_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(revoked, 1);
    db.execute_batch("DROP TRIGGER reject_ticket").unwrap();
    let active = writer
        .issue_ticket(&token, item, "offer", "grant", 14400)
        .unwrap();
    // The trigger succeeds; its deferred constraint only fails at COMMIT.
    db.execute_batch("CREATE TABLE missing_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE commit_probe(id INTEGER REFERENCES missing_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER reject_commit AFTER UPDATE ON compat_stream_tickets BEGIN
        INSERT INTO commit_probe VALUES(1); END;").unwrap();
    assert!(
        matches!(writer.revoke_ticket(&active),Err(Error::Storage(rusqlite::Error::SqliteFailure(e,_))) if e.extended_code==rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY)
    );
    let unchanged:bool=db.query_row("SELECT revoked_at IS NULL AND NOT EXISTS(SELECT 1 FROM commit_probe) FROM compat_stream_tickets WHERE ticket_hash=?",[hash(&active)],|r|r.get(0)).unwrap();
    assert!(unchanged);
    db.execute_batch("DROP TRIGGER reject_commit").unwrap();
    for (count, user, parent) in [(255, viewer, token.as_str()), (4095, other, foreign)] {
        db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?)
            INSERT INTO compat_stream_tickets SELECT printf('%064x',i),?,?,?,'offer','grant',unixepoch()+600,NULL FROM n",
            rusqlite::params![count,hash(parent),user,item]).unwrap();
        assert!(matches!(
            writer.issue_ticket(&token, item, "offer", "grant", 60),
            Err(Error::Limit)
        ));
        db.execute(
            "DELETE FROM compat_stream_tickets WHERE ticket_hash<>?",
            [hash(&active)],
        )
        .unwrap();
    }
}
