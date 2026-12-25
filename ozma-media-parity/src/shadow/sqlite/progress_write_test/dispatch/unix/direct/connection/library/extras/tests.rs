// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::tests::{exchange, oracle};
use super::*;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{TcpStream, UnixListener},
};

async fn reader(w: &Generation, path: &str, headers: &str, n: usize) -> BufReader<TcpStream> {
    let addr = w.router.addr;
    let mut reader = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}\r\n");
    reader.write_all(request.as_bytes()).await.unwrap();
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
    }
    let head = head.to_ascii_lowercase();
    for value in headers
        .split([' ', '"', '\r', '\n'])
        .filter(|s| s.len() == 43)
    {
        assert!(!head.contains(&value.to_ascii_lowercase()));
    }
    assert!(head.starts_with("http/1.1 200 "));
    for expected in [
        "content-type: application/octet-stream".to_owned(),
        "cache-control: no-store".to_owned(),
        format!("content-length: {n}"),
    ] {
        assert!(head.lines().any(|s| s == expected));
    }
    assert!(
        !head.contains("set-cookie:")
            && !head.contains("authorization:")
            && !head.contains("x-emby-token:")
    );
    reader
}

async fn binary(w: &Generation, c: &Value, headers: &str) {
    let mut left = c["length"].as_u64().unwrap() as usize;
    assert!((1..=MAX).contains(&left));
    let mut input = reader(w, c["path"].as_str().unwrap(), headers, left).await;
    let mut hash = Sha256::new();
    let mut buf = [0; 8192];
    while left > 0 {
        let n = left.min(buf.len());
        input.read_exact(&mut buf[..n]).await.unwrap();
        hash.update(&buf[..n]);
        left -= n;
    }
    assert_eq!(input.read(&mut buf).await.unwrap(), 0);
    assert_eq!(
        format!("{:x}", hash.finalize()),
        c["body"].as_str().unwrap()
    );
}

async fn interrupt(w: &Generation, t: &str, drift: bool) {
    let path = w.root.join(GATE);
    let listener = UnixListener::bind(&path).unwrap();
    let headers = format!("X-Emby-Token: {t}\r\n");
    let mut input = reader(w, "/Playback/BitrateTest?Size=5000000", &headers, MAX).await;
    let mut block = vec![1; BLOCK];
    input.read_exact(&mut block).await.unwrap();
    assert!(block.iter().all(|b| *b == 0));
    let (mut socket, _) = listener.accept().await.unwrap();
    fs::remove_file(path).unwrap();
    let epoch = w
        .root
        .join("compat")
        .join(ozma_capability::leases::EPOCH_FILE);
    let saved = fs::read(&epoch).unwrap();
    if drift {
        fs::write(&epoch, "99").unwrap();
    } else {
        assert_eq!(
            exchange(w, "POST", "/Sessions/Logout", &headers, "{}")
                .await
                .0,
            204
        );
    }
    socket.write_u8(1).await.unwrap();
    let e = input.read_u8().await.unwrap_err();
    if drift {
        fs::write(epoch, saved).unwrap();
    }
    assert!(matches!(
        e.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
}

fn seed(db: &Connection, rows: &[Value], tokens: &[String]) {
    let mut insert = db
        .prepare(
            "INSERT INTO compat_sessions(session_id,token_hash,user_id,item_id,offer_id,grant_id,
        device_id,device_name,started_at,updated_at,position_ticks,is_paused,state,stopped_at)
        VALUES(?,?,?,?,?,?,?,?,unixepoch()+?,unixepoch()+?,?,?,?,unixepoch()+?)",
        )
        .unwrap();
    for row in rows {
        let text = |i: usize| row[i].as_str().unwrap();
        let n = |i: usize| row[i].as_i64().unwrap();
        let hash = format!("{:x}", Sha256::digest(&tokens[n(1) as usize]));
        insert
            .execute(rusqlite::params![
                text(0),
                hash,
                text(2),
                text(3),
                text(4),
                text(5),
                text(6),
                text(7),
                n(8),
                n(9),
                n(10),
                n(11),
                text(12),
                row[13].as_i64()
            ])
            .unwrap();
    }
}
fn snapshot(db: &Connection) -> Value {
    let mut stmt=db.prepare("SELECT session_id,state,position_ticks,is_paused,stopped_at IS NOT NULL FROM compat_sessions ORDER BY session_id").unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>>>()
        .unwrap();
    json!(rows)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_extras_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let cases = oracle(&root, &["extras"]);
        if media {
            tickets::provision(&root);
        }
        for file in [LOG, ATTEMPTS] {
            fs::write(root.join(file), []).unwrap();
        }
        let index = Connection::open(root.join("index/native.sqlite")).unwrap();
        index.pragma_update(None, "journal_mode", "WAL").unwrap();
        let db = Connection::open(root.join("compat/compat.sqlite")).unwrap();
        let mut generation = 1;
        let mut worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        let mut tokens = Vec::new();
        for name in ["one", "two", "one"] {
            let body = json!({"Username":name,"Pw":format!("synthetic-{name}")});
            let (code, _, doc) = exchange(
                &worker,
                "POST",
                "/Users/AuthenticateByName",
                "",
                &body.to_string(),
            )
            .await;
            assert_eq!(code, 200);
            tokens.push(doc["AccessToken"].as_str().unwrap().to_owned());
        }
        let mut attempts = 0;
        let invalid = format!(
            "Authorization: MediaBrowser Token=\"{}\"\r\nX-Emby-Token: hidden-invalid\r\n",
            tokens[0]
        );
        for (method, path) in [
            ("GET", "/Sessions"),
            ("POST", "/Sessions/Capabilities/Full"),
            ("GET", "/Playback/BitrateTest"),
        ] {
            assert_eq!(exchange(&worker, method, path, &invalid, "").await.0, 401);
        }
        let version = |db: &Connection| {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let auth = format!("X-Emby-Token: {}\r\n", tokens[0]);
        fs::write(root.join(CONFIG), MOVIES).unwrap();
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            let before = version(&db);
            for (method, path, body) in [
                ("GET", "/Sessions", ""),
                ("GET", "/Playback/BitrateTest", ""),
                ("POST", "/Sessions/Capabilities/Full", "{}"),
            ] {
                assert_eq!(exchange(&worker, method, path, &auth, body).await.0, 503);
            }
            assert_eq!(before, version(&db));
            fs::write(epoch, saved).unwrap();
        }
        for (i, c) in cases.iter().enumerate() {
            if c["restart"] == true {
                worker.retire(cases[i - 1]["lost"] == true).await;
                generation += 1;
                worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .unwrap();
                assert_eq!(snapshot(&db), cases[i - 1]["rows"]);
            }
            fs::write(root.join(CONFIG), c["scope"].as_str().unwrap()).unwrap();
            index.execute_batch(c["sql"].as_str().unwrap()).unwrap();
            if let Some(rows) = c["seed"].as_array() {
                seed(&db, rows, &tokens);
            }
            let path = c["path"].as_str().unwrap();
            let headers = c["who"]
                .as_u64()
                .map(|i| {
                    let t = &tokens[i as usize];
                    if path.starts_with("/emby/") {
                        format!("Authorization: MediaBrowser Token=\"{t}\"\r\n")
                    } else {
                        format!("X-Emby-Token: {t}\r\n")
                    }
                })
                .unwrap_or_default();
            if c["logout"] == true {
                assert_eq!(
                    exchange(&worker, "POST", "/Sessions/Logout", &headers, "{}")
                        .await
                        .0,
                    204
                );
            }
            let before = version(&db);
            let native = version(&index);
            if c["binary"] == true {
                timeout(LIMIT, binary(&worker, c, &headers)).await.unwrap();
            } else {
                let lost = c["lost"] == true;
                if lost {
                    fs::write(root.join("lose-compat-response"), []).unwrap();
                }
                let size = c["size"].as_u64();
                let method = if size.is_some() { "POST" } else { "GET" };
                if size.is_some() && c["status"] != 401 {
                    attempts += 1;
                }
                let (status, head, doc) = exchange(
                    &worker,
                    method,
                    path,
                    &headers,
                    &"x".repeat(size.unwrap_or_default() as usize),
                )
                .await;
                for marker in tokens.iter().map(String::as_str).chain([
                    "grant:fixture:",
                    "offer:fixture:",
                    "token_hash",
                    "viewer:",
                ]) {
                    assert!(
                        !head.contains(&marker.to_ascii_lowercase())
                            && !doc.to_string().contains(marker)
                    );
                }
                if lost {
                    assert_eq!(status, 504);
                    fs::remove_file(root.join("lose-compat-response")).unwrap();
                } else {
                    assert_eq!(json!(status), c["status"], "{path}");
                    assert_eq!(doc, c["body"], "{path}");
                }
            }
            assert_eq!(native, version(&index));
            if !c["size"].is_null() || c["binary"] == true {
                assert_eq!(before, version(&db));
            }
            assert_eq!(snapshot(&db), c["rows"], "{path}");
            assert_eq!(fs::read(root.join(LOG)).unwrap(), vec![b'C'; attempts]);
        }
        timeout(LIMIT, interrupt(&worker, &tokens[2], true))
            .await
            .unwrap();
        timeout(LIMIT, interrupt(&worker, &tokens[2], false))
            .await
            .unwrap();
        worker.retire(false).await;
    }
}
