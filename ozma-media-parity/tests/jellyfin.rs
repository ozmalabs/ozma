#![cfg(unix)]

use ozma_media_parity::jellyfin::{authorize, Catalog, Decision};
use rusqlite::Connection;
use serde::Deserialize;
use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::Command,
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
    let out = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", &root.0)
        .env("TMPDIR", &root.0)
        .current_dir(&root.0)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "isolated Python compatibility fixture failed"
    );
    let data: Fixture = serde_json::from_slice(&out.stdout).unwrap();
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
    let find = |label: &str| data.rows.iter().find(|r| r.label == label).unwrap();
    let ticket = find("ticket-alone");
    let header = find("fallback-emby");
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
