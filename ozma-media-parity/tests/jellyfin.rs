#![cfg(unix)]

#[path = "jellyfin/crash.rs"]
mod crash;
#[path = "jellyfin/hls.rs"]
mod hls;
#[path = "jellyfin/loopback.rs"]
mod loopback;
#[path = "jellyfin/mutations.rs"]
mod mutations;
#[path = "jellyfin/sessions.rs"]
mod sessions;

use ozma_media_parity::jellyfin::{authorize, Catalog, Decision, DirectStream};
use rusqlite::Connection;
use serde::Deserialize;
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

struct PrivateDir(PathBuf);
impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
struct Fixture {
    users: Vec<String>,
    scope: String,
    viewer: String,
    rows: Vec<Request>,
}

#[derive(Deserialize)]
struct Request {
    label: String,
    path: String,
    ticket: Option<String>,
    headers: Vec<(String, String)>,
    status: u16,
    via_ticket: bool,
    response_headers: std::collections::BTreeMap<String, String>,
    body: Vec<u8>,
}

#[test]
fn direct_stream_credentials_match_controller_and_recheck_commits() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("jf-{}-{stamp}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let mut child = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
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
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut batch = || -> Fixture {
        serde_json::from_str(&lines.next().expect("Python fixture exited").unwrap()).unwrap()
    };
    let data = batch();
    let stream = DirectStream::open(&root.0).unwrap();
    let db = root.0.join("compat.sqlite");
    let original = fs::read(&db).unwrap();
    let catalog = Catalog {
        viewer: &data.viewer,
        scope: &data.scope,
        users: &data.users,
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let compare = |rows: &[Request], count: usize| {
        assert_eq!(rows.len(), count * 2);
        for (i, r) in rows.iter().enumerate() {
            assert!(r.path.starts_with(if i < count {
                "/Videos/"
            } else {
                "/emby/Videos/"
            }));
            let response = stream
                .get(&catalog, &r.path, r.ticket.as_deref(), &r.headers)
                .unwrap();
            assert_eq!(response.status, r.status, "{}", r.label);
            assert_eq!(response.headers, r.response_headers, "{}", r.label);
            assert!(response.body == r.body, "body mismatch: {}", r.label);
        }
    };
    compare(&data.rows, 19);
    let check = |r: &Request| {
        authorize(&db, &catalog, &r.path, r.ticket.as_deref(), &r.headers, now).unwrap()
    };
    assert_eq!(data.rows.len(), 38);
    for (prefix, rows) in ["/Videos/", "/emby/Videos/"]
        .into_iter()
        .zip(data.rows.as_chunks::<19>().0)
    {
        let mut labels = std::collections::HashSet::new();
        for r in rows {
            assert!(r.path.starts_with(prefix) && labels.insert(&r.label));
            let expected = match r.status {
                401 => Decision::Unauthorized,
                403 => Decision::Forbidden,
                200 | 206 | 416 if r.via_ticket => Decision::Ticket {
                    offer: "offer".into(),
                    grant: "grant".into(),
                },
                200 | 206 | 416 => Decision::Login,
                _ => panic!("unexpected controller response"),
            };
            assert_eq!(check(r), expected, "{prefix}{}", r.label);
        }
    }
    assert!(original == fs::read(&db).unwrap());
    for count in [2, 8, 1] {
        writeln!(child.stdin.as_mut().unwrap(), "next").unwrap();
        compare(&batch().rows, count);
    }
    writeln!(child.stdin.as_mut().unwrap(), "next").unwrap();
    assert!(child.wait().unwrap().success());
    let find = |label: &str| data.rows.iter().find(|r| r.label == label).unwrap();
    let ticket = find("ticket-alone");
    let header = find("fallback-emby");
    // Even identical bytes at a different location cannot replace the fixture.
    let sample = root.0.join("source/sample.mp4");
    let other = root.0.join("other.mp4");
    fs::write(&other, b"0123456789abcdef").unwrap();
    fs::remove_file(&sample).unwrap();
    std::os::unix::fs::symlink(other, &sample).unwrap();
    assert!(DirectStream::open(&root.0).is_err());
    let denied = stream
        .get(&catalog, &header.path, None, &header.headers)
        .unwrap();
    assert_eq!(denied.status, 404);
    assert_eq!(denied.headers["content-type"], "application/json");
    let mut duplicates = header.headers.clone();
    duplicates.insert(0, ("X-Emby-Token".into(), "invalid".into()));
    assert_eq!(
        authorize(&db, &catalog, &header.path, None, &duplicates, now).unwrap(),
        Decision::Unauthorized
    );
    duplicates.reverse();
    assert_eq!(
        authorize(&db, &catalog, &header.path, None, &duplicates, now).unwrap(),
        Decision::Login
    );
    let conn = Connection::open(&db).unwrap();
    // Preserve child rows so that the join must independently reject a dead parent.
    conn.execute("UPDATE compat_tokens SET expires_at=? WHERE user_id=? AND expires_at>? AND revoked_at IS NULL", rusqlite::params![now, data.viewer, now]).unwrap();
    assert_eq!(check(ticket), Decision::Unauthorized);
    assert_eq!(check(header), Decision::Unauthorized);
    conn.execute(
        "UPDATE compat_tokens SET expires_at=?+600 WHERE expires_at=?",
        [now, now],
    )
    .unwrap();
    assert!(matches!(check(ticket), Decision::Ticket { .. }));
    assert_eq!(check(header), Decision::Login);
    conn.execute(
        "UPDATE compat_tokens SET revoked_at=? WHERE user_id=?",
        rusqlite::params![now, data.viewer],
    )
    .unwrap();
    assert_eq!(check(ticket), Decision::Unauthorized);
    assert_eq!(check(header), Decision::Unauthorized);
    conn.execute("DROP TABLE compat_stream_tickets", [])
        .unwrap();
    let foreign = find("wrong-ticket-user");
    assert!(authorize(
        &db,
        &catalog,
        &foreign.path,
        foreign.ticket.as_deref(),
        &foreign.headers,
        now
    )
    .is_err());
}
