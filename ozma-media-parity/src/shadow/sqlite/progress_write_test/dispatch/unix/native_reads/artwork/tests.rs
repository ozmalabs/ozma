// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use direct::connection::tests::{exchange, oracle};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{TcpSocket, TcpStream, UnixListener},
};

type Reader = BufReader<TcpStream>;
struct Image<'a> {
    case: &'a Value,
    credential: String,
}
impl Image<'_> {
    async fn request(&self, w: &Generation, status: u16) -> Reader {
        let addr = w.router.addr;
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(32768).unwrap();
        let mut reader = BufReader::new(socket.connect(addr).await.unwrap());
        let path = self.case["path"].as_str().unwrap();
        let wire=format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n{}\r\n",self.credential);
        reader.write_all(wire.as_bytes()).await.unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
        }
        hls::contained(head.as_bytes(), None);
        assert_eq!(
            head.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            status
        );
        let head = head.to_ascii_lowercase();
        for name in [
            "authorization:",
            "x-emby-token:",
            "set-cookie:",
            "location:",
            "transfer-encoding:",
        ] {
            assert!(!head.contains(name));
        }
        if status == 200 {
            let check = |name: &str, expected: &str| {
                let values = head
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .filter(|(key, _)| *key == name)
                    .map(|(_, v)| v.trim())
                    .collect::<Vec<_>>();
                assert_eq!(values, [expected], "{name}");
            };
            for (k, v) in self.case["headers"].as_object().unwrap() {
                check(k, v.as_str().unwrap());
            }
            check("content-length", &self.case["length"].to_string());
            check(
                "etag",
                &format!("\"{}\"", self.case["digest"].as_str().unwrap()),
            );
            check("cache-control", "private, max-age=3600");
            check("content-type", "image/png");
            if path.starts_with("/api/") {
                assert!(!head.contains("x-content-type-options:"));
            } else {
                check("x-content-type-options", "nosniff");
            }
        }
        reader
    }
    async fn finish(&self, mut reader: Reader, first: &[u8]) {
        let mut hash = Sha256::new();
        hash.update(first);
        let mut remaining = self.case["length"].as_u64().unwrap() as usize - first.len();
        let mut buf = [0; 8192];
        while remaining != 0 {
            let n = buf.len().min(remaining);
            reader.read_exact(&mut buf[..n]).await.unwrap();
            hash.update(&buf[..n]);
            remaining -= n;
        }
        assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
        assert_eq!(format!("{:x}", hash.finalize()), self.case["digest"]);
    }
    async fn full(&self, w: &Generation) {
        self.finish(self.request(w, 200).await, &[]).await;
    }
    async fn pause(&self, w: &Generation) -> (Reader, UnixStream, Vec<u8>) {
        let path = w.root.join(GATE);
        let listener = UnixListener::bind(&path).unwrap();
        let mut reader = self.request(w, 200).await;
        let mut block = vec![0; BLOCK];
        reader.read_exact(&mut block).await.unwrap();
        let file = if self.case["length"] == 8388608 {
            "large"
        } else {
            "blocks"
        };
        let mut expected = vec![0; BLOCK];
        fs::File::open(w.root.join(ART_ROOT).join(file))
            .unwrap()
            .read_exact(&mut expected)
            .unwrap();
        assert!(block == expected);
        let (gate, _) = listener.accept().await.unwrap();
        fs::remove_file(path).unwrap();
        (reader, gate, block)
    }
    async fn interrupt(&self, w: &Generation, change: impl FnOnce()) {
        let (reader, gate, _) = self.pause(w).await;
        change();
        truncate(reader, gate, b'r').await;
    }
    async fn slow(&self, w: &Generation) {
        let count = w.root.join(COUNT);
        fs::write(&count, []).unwrap();
        let reader = self.request(w, 200).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!((1..512).contains(&fs::metadata(&count).unwrap().len()));
        self.finish(reader, &[]).await;
        assert_eq!(fs::read(&count).unwrap(), vec![b'.'; 512]);
        fs::remove_file(count).unwrap();
        let (reader, mut gate, _) = self.pause(w).await;
        drop(reader);
        let _ = gate.write_u8(1).await;
        assert_eq!(timeout(LIMIT, gate.read_u8()).await.unwrap().unwrap(), b'c');
    }
}
async fn truncate(mut reader: Reader, mut gate: UnixStream, why: u8) {
    if why == b'r' {
        gate.write_u8(1).await.unwrap();
    }
    assert_eq!(gate.read_u8().await.unwrap(), why);
    assert!(matches!(
        reader.read_u8().await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn artwork_revocation_over_tcp() {
    for media in [false, true] {
        timeout(Duration::from_secs(150), exercise(media))
            .await
            .unwrap();
    }
}
async fn exercise(media: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let cases = oracle(&root, &["assets"]);
    let load = |name: &str| {
        serde_json::from_slice::<Value>(
            &fs::read(root.join("private/connection").join(name)).unwrap(),
        )
        .unwrap()
    };
    let native = load("native-art.json");
    let fixture = load("assets.json");
    let token = |i: usize| fixture["tokens"][i].as_str().unwrap();
    let image = |prefix: &str, kind: &str, i: usize| {
        let path = format!(
            "{prefix}/Items/{}/Images/{kind}",
            fixture["item"].as_str().unwrap()
        );
        Image {
            case: cases
                .iter()
                .find(|c| c["path"] == path && c["status"] == 200)
                .unwrap(),
            credential: if prefix.is_empty() {
                format!("X-Emby-Token: {}\r\n", token(i))
            } else {
                format!("Authorization: MediaBrowser Token=\"{}\"\r\n", token(i))
            },
        }
    };
    if media {
        tickets::provision(&root);
    }
    let mut w = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    let jwt = w.auth.issue(USER, &[Scope::Read]);
    let bearer = |i: usize, t: &str| Image {
        case: &native[i],
        credential: format!("Authorization: Bearer {t}\r\n"),
    };
    let small = bearer(0, &jwt);
    let collection = bearer(2, &jwt);
    let jf = image("", "Banner/0", 0);
    let alias = image("/emby", "Banner/0", 2);
    let index = rusqlite::Connection::open(root.join("index/native.sqlite")).unwrap();
    let compat = rusqlite::Connection::open(root.join("compat/compat.sqlite")).unwrap();
    let asset = root.join(ART_ROOT).join("blocks");
    let original = fs::read(&asset).unwrap();
    let mut bad = original.clone();
    bad[BLOCK + 1] ^= 1;
    let saved = root.join("private/saved-art");
    drop(
        bearer(0, &w.auth.issue("fixture-user-2", &[Scope::Read]))
            .request(&w, 403)
            .await,
    );
    drop(
        bearer(0, &w.auth.issue(USER, &[Scope::Write]))
            .request(&w, 403)
            .await,
    );
    drop(image("", "Banner/0", 1).request(&w, 403).await);
    for sample in [&small, &collection, &jf, &alias] {
        sample.full(&w).await;
        let entity = if sample.case["path"]
            .as_str()
            .unwrap()
            .contains("/collection/")
        {
            "collection"
        } else {
            "item"
        };
        let set = |state: &str| {
            assert_eq!(index.execute("UPDATE media_migration_artwork SET state=? WHERE principal_scope=? AND entity_type=? AND image_type='Banner'",params![state,OWNER,entity]).unwrap(),1)
        };
        sample.interrupt(&w, || set("stale")).await;
        drop(sample.request(&w, 404).await);
        set("current");
        let change = |name: &str| {
            assert_eq!(index.execute("UPDATE media_migration_artwork SET relative_path=? WHERE principal_scope=? AND entity_type=? AND image_type='Banner'",params![name,OWNER,entity]).unwrap(),1)
        };
        sample.interrupt(&w, || change("pixel")).await;
        change("blocks");
        sample
            .interrupt(&w, || fs::write(&asset, &bad).unwrap())
            .await;
        drop(sample.request(&w, 503).await);
        fs::write(&asset, &original).unwrap();
        sample
            .interrupt(&w, || {
                fs::rename(&asset, &saved).unwrap();
                fs::copy(&saved, &asset).unwrap();
            })
            .await;
        fs::rename(&saved, &asset).unwrap();
        for (_, _, dir) in STORES {
            let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
            let prev = fs::read(&epoch).unwrap();
            sample
                .interrupt(&w, || fs::write(&epoch, "99").unwrap())
                .await;
            fs::write(epoch, prev).unwrap();
        }
    }
    let binding = root.join("private/art-configured");
    small
        .interrupt(&w, || fs::write(&binding, "fixture-user-2").unwrap())
        .await;
    drop(small.request(&w, 403).await);
    fs::write(binding, USER).unwrap();
    let scope = root.join("private/connection/library-scope");
    alias
        .interrupt(&w, || fs::write(&scope, "viewer:other").unwrap())
        .await;
    fs::write(scope, OWNER).unwrap();
    let mapping = |id: &str| {
        assert_eq!(
            compat
                .execute(
                    "UPDATE compat_item_ids SET provider_item_id=? WHERE compat_id=?",
                    [id, fixture["item"].as_str().unwrap()]
                )
                .unwrap(),
            1
        )
    };
    jf.interrupt(&w, || mapping("fx-other")).await;
    mapping("fx-a");
    let login = format!("{:x}", Sha256::digest(token(0)));
    let expiry = |seconds: i64| {
        assert_eq!(
            compat
                .execute(
                    "UPDATE compat_tokens SET expires_at=unixepoch()+? WHERE token_hash=?",
                    params![seconds, login]
                )
                .unwrap(),
            1
        )
    };
    jf.interrupt(&w, || expiry(0)).await;
    drop(jf.request(&w, 401).await);
    expiry(43200);
    let users = root.join("private/connection/users.json");
    let data = fs::read(&users).unwrap();
    let mut doc: Value = serde_json::from_slice(&data).unwrap();
    doc["users"].as_array_mut().unwrap().remove(0);
    alias
        .interrupt(&w, || fs::write(&users, doc.to_string()).unwrap())
        .await;
    fs::write(users, data).unwrap();
    let (a, ga, _) = jf.pause(&w).await;
    let (b, mut gb, bytes) = alias.pause(&w).await;
    assert_eq!(
        exchange(&w, "POST", "/Sessions/Logout", &jf.credential, "{}")
            .await
            .0,
        204
    );
    truncate(a, ga, b'r').await;
    gb.write_u8(1).await.unwrap();
    alias.finish(b, &bytes).await;
    assert_eq!(gb.read_u8().await.unwrap(), b'd');
    drop(jf.request(&w, 401).await);
    let (reader, mut gate, bytes) = small.pause(&w).await;
    w.auth.revoke_token(&jwt).unwrap();
    drop(small.request(&w, 401).await);
    gate.write_u8(1).await.unwrap();
    small.finish(reader, &bytes).await;
    assert_eq!(gate.read_u8().await.unwrap(), b'd');
    let admin = w.auth.issue(USER, &[Scope::Admin]);
    bearer(1, &admin).slow(&w).await;
    image("/emby", "Backdrop/2", 2).slow(&w).await;
    let (r1, g1, _) = bearer(0, &admin).pause(&w).await;
    let (r2, g2, _) = alias.pause(&w).await;
    w.retire(false).await;
    truncate(r1, g1, b's').await;
    truncate(r2, g2, b's').await;
    let mut next = Generation::with_profile(&root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    alias.full(&next).await;
    drop(jf.request(&next, 401).await);
    bearer(0, &next.auth.issue(USER, &[Scope::Read]))
        .full(&next)
        .await;
    next.retire(false).await;
}
