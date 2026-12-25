// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use rusqlite::Connection;
use std::collections::HashMap;

pub(in super::super::super) fn oracle(root: &Path, args: &[&str]) -> Vec<Value> {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/direct/connection/oracle.py"
    );
    let out = std::process::Command::new("python3")
        .args(["-IB", script])
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

pub(in super::super::super) async fn exchange(
    w: &Generation,
    method: &str,
    path: &str,
    headers: &str,
    body: &str,
) -> (u16, String, Value) {
    let addr = w.router.addr;
    let wire=format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nCookie: ozma_session=hidden-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer hidden-carrier\r\n{headers}Content-Length: {}\r\n\r\n{body}",body.len());
    let mut bytes = Vec::new();
    timeout(Duration::from_secs(35), async {
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket.write_all(wire.as_bytes()).await.unwrap();
        socket.take(16385).read_to_end(&mut bytes).await.unwrap();
    })
    .await
    .unwrap();
    assert!(bytes.len() <= 16384);
    let raw = std::str::from_utf8(&bytes).unwrap();
    for marker in [
        "synthetic-one",
        "synthetic-two",
        "hidden-",
        "$argon2",
        "password_hash",
        "connect_account_id",
        w.root.to_str().unwrap(),
    ] {
        assert!(!raw.contains(marker), "private field on {method}");
    }
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let code = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let head = head.to_ascii_lowercase();
    for name in [
        "set-cookie:",
        "authorization:",
        "location:",
        "x-emby-token:",
    ] {
        assert!(!head.contains(name));
    }
    (
        code,
        head,
        if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body).unwrap()
        },
    )
}

fn snapshot(root: &Path, db: &Connection, c: &Value) {
    let mut stmt = db
        .prepare("SELECT user_id,revoked_at IS NOT NULL FROM compat_tokens ORDER BY 1,2")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(json!(rows), c["rows"]);
    let mut seen = UserStore::open(root.join(USERS))
        .list()
        .into_iter()
        .filter(|u| u.last_seen.as_f64().unwrap() > 0.0)
        .map(|u| u.id)
        .collect::<Vec<_>>();
    seen.sort();
    assert_eq!(json!(seen), c["seen"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_connections_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let cases = oracle(&root, &[]);
        if media {
            tickets::provision(&root);
        }
        fs::write(root.join(ATTEMPTS), []).unwrap();
        let db = Connection::open(root.join("compat/compat.sqlite")).unwrap();
        let mut generation = 1;
        let mut w = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        let mut tokens = HashMap::from([("invalid", "hidden-invalid".to_owned())]);
        let mut attempts = 0;
        let dashboard = w.auth.issue("alice", &[Scope::Admin]);
        let (code, _, doc) = exchange(
            &w,
            "GET",
            "/Users/Me",
            &format!("Authorization: Bearer {dashboard}\r\n"),
            "",
        )
        .await;
        assert_eq!(code, 401);
        assert!(!doc.to_string().contains(&dashboard));
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            let login = cases.iter().find(|c| c["issue"] == "a").unwrap();
            assert_eq!(
                exchange(
                    &w,
                    "POST",
                    "/Users/AuthenticateByName",
                    "",
                    &login["body"].to_string()
                )
                .await
                .0,
                503
            );
            fs::write(epoch, saved).unwrap();
            snapshot(&root, &db, &cases[0]);
        }
        for (i, c) in cases.iter().enumerate() {
            if c["restart"] == true {
                w.retire(cases[i - 1]["lost"] == true).await;
                generation += 1;
                w = Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .unwrap();
                snapshot(&root, &db, &cases[i - 1]);
            }
            if c["fill"] == true {
                let uid = cases.iter().find(|c| c["issue"] == "a").unwrap()["doc"]["User"]["Id"]
                    .as_str()
                    .unwrap();
                let count: i64 = db
                    .query_row(
                        "SELECT count(*) FROM compat_tokens WHERE user_id=?",
                        [uid],
                        |r| r.get(0),
                    )
                    .unwrap();
                for n in count..64 {
                    db.execute(
                        "INSERT INTO compat_tokens(token_hash,user_id,expires_at) VALUES(?,?,unixepoch()+43200)",
                        rusqlite::params![format!("{n:064x}"),uid],
                    ).unwrap();
                }
            }
            let field = |k: &str| c[k].as_str().unwrap();
            let issue = field("issue");
            let mut path = field("path").to_owned();
            if let Some(t) = tokens.get(field("query")) {
                path += &format!("?api_key={t}");
            }
            if let Some(t) = tokens.get(field("expire")) {
                assert_eq!(
                    db.execute(
                        "UPDATE compat_tokens SET expires_at=unixepoch()-1 WHERE token_hash=?",
                        [format!("{:x}", Sha256::digest(t))]
                    )
                    .unwrap(),
                    1
                );
            }
            let mut headers = String::new();
            if let Some(t) = tokens.get(field("browser")) {
                headers += &format!("Authorization: MediaBrowser Token=\"{t}\"\r\n");
            }
            if let Some(t) = tokens.get(field("emby")) {
                headers += &format!("X-Emby-Token: {t}\r\n");
            }
            if !issue.is_empty() {
                headers += &format!(
                    "X-Emby-Device-Id: {}\r\n\
                    X-Emby-Device-Name: synthetic TV\r\nX-Emby-Client: test\r\n",
                    "x".repeat(140)
                );
            }
            let lost = c["lost"] == true;
            if lost {
                fs::write(root.join("lose-compat-response"), []).unwrap();
            }
            let body = if c["body"].is_null() {
                String::new()
            } else {
                c["body"].to_string()
            };
            let (code, head, mut doc) = exchange(&w, field("method"), &path, &headers, &body).await;
            if !issue.is_empty() || c["status"] == 429 {
                attempts += 1;
            }
            assert_eq!(fs::read(root.join(ATTEMPTS)).unwrap(), vec![b'L'; attempts]);
            if lost {
                assert_eq!(code, 504);
                assert!(doc.get("AccessToken").is_none());
                fs::remove_file(root.join("lose-compat-response")).unwrap();
            } else {
                assert_eq!(json!(code), c["status"], "{}", field("path"));
                if !issue.is_empty() {
                    let value = doc.as_object_mut().unwrap().remove("AccessToken").unwrap();
                    let t = value.as_str().unwrap();
                    assert_eq!(t.len(), 43);
                    assert!(t
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
                    assert!(head.contains("cache-control: no-store"));
                    assert!(!tokens.values().any(|s| s == t));
                    let ttl: i64 = db
                        .query_row(
                            "SELECT expires_at-unixepoch() FROM compat_tokens
                         WHERE token_hash=? AND user_id=? AND revoked_at IS NULL",
                            [
                                &format!("{:x}", Sha256::digest(t)),
                                doc["User"]["Id"].as_str().unwrap(),
                            ],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert!((TTL - 60..=TTL).contains(&ttl));
                    tokens.insert(issue, t.to_owned());
                }
                if code == 422 {
                    assert_eq!(doc, json!({"detail":"Invalid login request"}));
                } else {
                    assert_eq!(doc, c["doc"], "{}", field("path"));
                }
                if c["retry"] == "60" {
                    assert!(head.contains("retry-after: 60"));
                }
            }
            for t in tokens.values() {
                assert!(!head.contains(&t.to_ascii_lowercase()) && !doc.to_string().contains(t));
            }
            snapshot(&root, &db, c);
        }
        w.retire(false).await;
        drop(db);
        for path in [USERS, ATTEMPTS, "compat/compat.sqlite"] {
            let bytes = fs::read(root.join(path)).unwrap();
            for secret in tokens.values().map(String::as_str).chain([
                "synthetic-one",
                "synthetic-two",
                "hidden-wrong",
            ]) {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "plaintext in {path}"
                );
            }
        }
    }
}
