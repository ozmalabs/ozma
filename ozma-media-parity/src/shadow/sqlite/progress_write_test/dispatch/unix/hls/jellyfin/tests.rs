// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use rusqlite::Connection;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UnixListener},
};

struct Client {
    fixture: Value,
}
impl Client {
    fn segment(&self) -> String {
        format!(
            "/Videos/{}/hls/{}/{SESSION}/{}",
            self.fixture["item"].as_str().unwrap(),
            self.fixture["play"].as_str().unwrap(),
            ASSETS[2]
        )
    }
    async fn open(
        &self,
        w: &Generation,
        path: &str,
        user: &Value,
        ticket: &Value,
    ) -> (u16, String, BufReader<TcpStream>) {
        let addr = w.router.addr;
        let mut target = path.to_owned();
        if ticket == "duplicate" {
            target += &format!(
                "?api_key=invalid&api_key={}&PlaySessionId={}",
                self.fixture["tickets"][0].as_str().unwrap(),
                self.fixture["play"].as_str().unwrap()
            );
        }
        if ticket == "reverse" {
            target += &format!(
                "?api_key={}&PlaySessionId={}&api_key=invalid",
                self.fixture["tickets"][0].as_str().unwrap(),
                self.fixture["play"].as_str().unwrap()
            );
        }
        let mut headers = String::new();
        if let Some(i) = ticket.as_u64() {
            target += &format!(
                "?api_key={}&PlaySessionId={}",
                self.fixture["tickets"][i as usize].as_str().unwrap(),
                self.fixture["play"].as_str().unwrap()
            );
        }
        if let Some(i) = user.as_u64() {
            let token = self.fixture["tokens"][i as usize].as_str().unwrap();
            headers = if path.starts_with("/emby/") {
                format!("Authorization: MediaBrowser Token=\"{token}\"\r\n")
            } else {
                format!("X-Emby-Token: {token}\r\n")
            };
        }
        let mut reader = BufReader::new(TcpStream::connect(addr).await.unwrap());
        let req=format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n{headers}\r\n");
        reader.write_all(req.as_bytes()).await.unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
        }
        contained(head.as_bytes(), None);
        for k in ["tokens", "tickets"] {
            for t in self.fixture[k].as_array().unwrap() {
                assert!(!head.contains(t.as_str().unwrap()));
            }
        }
        for key in [
            "authorization:",
            "set-cookie:",
            "location:",
            "x-emby-token:",
        ] {
            assert!(!head.to_lowercase().contains(key));
        }
        (
            head.split_whitespace().nth(1).unwrap().parse().unwrap(),
            head,
            reader,
        )
    }
    async fn compare(&self, w: &Generation, c: &Value) {
        let path = c["path"].as_str().unwrap();
        if c["abi"] == "duplicate" {
            assert_eq!(c["status"], 200);
            let (status, _, _) = self.open(w, path, &Value::Null, &c["abi"]).await;
            assert_eq!(status, 401);
            return;
        }
        if c["abi"] == "reverse" {
            assert_eq!(c["status"], 401);
            let (status, _, input) = self.open(w, path, &Value::Null, &c["abi"]).await;
            assert_eq!(status, 200);
            let mut body = Vec::new();
            input.take(16385).read_to_end(&mut body).await.unwrap();
            assert!(body.len() <= BLOCK && body.starts_with(b"#EXTM3U"));
            return;
        }
        let (code, head, mut reader) = self.open(w, path, &c["user"], &c["ticket"]).await;
        assert_eq!(json!(code), c["status"], "{path}");
        if code != 200 {
            let mut bytes = Vec::new();
            reader.take(4097).read_to_end(&mut bytes).await.unwrap();
            assert!(bytes.len() <= 4096);
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if c["abi"] == true {
                assert_eq!(
                    c["error"],
                    json!({"detail":"A scoped playback ticket is required"})
                );
                assert_eq!(body, json!({"error":AUTH}));
            } else {
                assert_eq!(body, c["error"], "{path}");
            }
            return;
        }
        for (name, value) in c["headers"].as_object().unwrap() {
            let fields = head
                .lines()
                .filter_map(|s| s.split_once(':'))
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim())
                .collect::<Vec<_>>();
            assert_eq!(fields, [value.as_str().unwrap()], "{path}: {name}");
        }
        let n = c["length"].as_u64().unwrap() as usize;
        assert!((1..=8388608).contains(&n));
        assert!(
            head.to_lowercase()
                .lines()
                .any(|s| s == format!("content-length: {n}")),
            "{path}"
        );
        let mut buf = [0; 8192];
        let mut hash = Sha256::new();
        let mut left = n;
        while left > 0 {
            let len = left.min(buf.len());
            reader.read_exact(&mut buf[..len]).await.unwrap();
            hash.update(&buf[..len]);
            left -= len;
        }
        assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
        assert_eq!(
            format!("{:x}", hash.finalize()),
            c["digest"].as_str().unwrap(),
            "{path}"
        );
    }
    async fn interrupt(&self, w: &Generation, change: impl FnOnce()) {
        let path = w.root.join("block.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (code, _, mut reader) = self.open(w, &self.segment(), &Value::Null, &json!(0)).await;
        assert_eq!(code, 200);
        let mut block = vec![0; BLOCK];
        reader.read_exact(&mut block).await.unwrap();
        let expected = fs::read(w.root.join("hls").join(SESSION).join(ASSETS[2])).unwrap();
        assert!(block == expected[..BLOCK]);
        let (mut gate, _) = listener.accept().await.unwrap();
        fs::remove_file(path).unwrap();
        change();
        gate.write_u8(1).await.unwrap();
        assert_eq!(gate.read_u8().await.unwrap(), b'r');
        assert!(matches!(
            reader.read_u8().await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_assets_match_python_over_tcp() {
    for media in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        let cases = direct::connection::tests::oracle(&root, &["assets"]);
        let client = Client {
            fixture: serde_json::from_slice(
                &fs::read(root.join("private/connection/assets.json")).unwrap(),
            )
            .unwrap(),
        };
        if media {
            tickets::provision(&root);
        }
        let index = Connection::open(root.join("index/native.sqlite")).unwrap();
        index.pragma_update(None, "journal_mode", "WAL").unwrap();
        let db = Connection::open(root.join("compat/compat.sqlite")).unwrap();
        let mut generation = 1;
        let mut worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        timeout(
            LIMIT,
            client.interrupt(&worker, || {
                db.execute_batch("UPDATE compat_stream_tickets SET revoked_at=unixepoch()")
                    .unwrap();
            }),
        )
        .await
        .unwrap();
        db.execute_batch("UPDATE compat_stream_tickets SET revoked_at=NULL")
            .unwrap();
        timeout(
            LIMIT,
            client.interrupt(&worker, || {
                db.execute_batch("UPDATE compat_sessions SET state='stopped'")
                    .unwrap();
            }),
        )
        .await
        .unwrap();
        db.execute_batch("UPDATE compat_sessions SET state='playing'")
            .unwrap();
        let revoke = |at: Option<&str>| {
            assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND grant_id=?",rusqlite::params![at,SCOPE,client.fixture["grant"].as_str().unwrap()]).unwrap(),1)
        };
        timeout(
            LIMIT,
            client.interrupt(&worker, || revoke(Some("2025-01-01T00:00:00+00:00"))),
        )
        .await
        .unwrap();
        revoke(None);
        let package = root.join("hls").join(SESSION);
        let segment = package.join(ASSETS[2]);
        let original = fs::read(&segment).unwrap();
        let mut changed = original.clone();
        changed[BLOCK] ^= 1;
        timeout(
            LIMIT,
            client.interrupt(&worker, || fs::write(&segment, &changed).unwrap()),
        )
        .await
        .unwrap();
        fs::write(&segment, original).unwrap();
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "99").unwrap();
            assert_eq!(
                client
                    .open(&worker, &client.segment(), &Value::Null, &json!(0))
                    .await
                    .0,
                503
            );
            assert_eq!(
                client
                    .open(
                        &worker,
                        cases[0]["path"].as_str().unwrap(),
                        &json!(0),
                        &Value::Null
                    )
                    .await
                    .0,
                503
            );
            fs::write(epoch, saved).unwrap();
        }
        for name in ASSETS {
            let file = package.join(name);
            let original = fs::read(&file).unwrap();
            let mut bad = original.clone();
            bad[0] ^= 1;
            fs::write(&file, &bad).unwrap();
            let path = client.segment().replace(ASSETS[2], name);
            assert_eq!(
                client.open(&worker, &path, &Value::Null, &json!(0)).await.0,
                404
            );
            fs::write(file, original).unwrap();
        }
        let version = |db: &Connection| {
            db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        for c in cases {
            if c["restart"] == true {
                worker.retire(false).await;
                generation += 1;
                worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
                    .await
                    .unwrap();
            }
            db.execute_batch(c["compat"].as_str().unwrap()).unwrap();
            index.execute_batch(c["sql"].as_str().unwrap()).unwrap();
            let before = (version(&db), version(&index));
            timeout(LIMIT, client.compare(&worker, &c)).await.unwrap();
            assert_eq!(before, (version(&db), version(&index)));
        }
        worker.retire(false).await;
    }
}
