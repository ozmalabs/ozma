// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::{capture_fixture, hls, workspace};
use super::*;
use source_peer::Case::{Link, Outside, Ready, Withdraw, WrongViewer};
use tokio::{
    io::AsyncReadExt,
    net::{TcpStream, UnixListener},
};

#[path = "streaming.rs"]
mod streaming;
#[path = "ticket_test.rs"]
mod ticket_test;

struct Reply {
    head: String,
    body: Vec<u8>,
}
impl Reply {
    fn has(&self, line: &str) {
        assert!(
            self.head.lines().any(|h| h.eq_ignore_ascii_case(line)),
            "missing {line}"
        );
    }
}
async fn fetch(
    worker: &Generation,
    id: &str,
    token: Option<&str>,
    method: &str,
    fields: &str,
    status: u16,
) -> Reply {
    let addr = worker.router.addr;
    let auth = token
        .map(|v| format!("Authorization: Bearer {v}\r\n"))
        .unwrap_or_default();
    let path = format!("/api/v1/media/offers/{}/content", id.replace(':', "%3A"));
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{auth}{fields}\r\n"
    );
    let mut bytes = Vec::new();
    timeout(LIMIT, async {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        socket.write_all(request.as_bytes()).await.unwrap();
        socket
            .take(80 * 1024)
            .read_to_end(&mut bytes)
            .await
            .unwrap();
    })
    .await
    .unwrap();
    assert!(bytes.len() < 80 * 1024 && contained(&bytes));
    for marker in [
        b"ozma_media_content".as_slice(),
        b"eyJhbGci",
        b"set-cookie:",
    ] {
        assert!(!bytes
            .windows(marker.len())
            .any(|w| w.eq_ignore_ascii_case(marker)));
    }
    hls::contained(&bytes, token);
    let end = bytes.windows(4).position(|s| s == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    assert_eq!(
        head.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap(),
        status,
        "{method} content response"
    );
    let body = bytes.split_off(end + 4);
    if status >= 400 && status != 412 {
        assert!(
            body.len() < 1024
                && (body.is_empty() || serde_json::from_slice::<Value>(&body).is_ok()),
            "status {status}, {} bytes",
            body.len()
        );
    }
    if method == "HEAD" || matches!(status, 304 | 412) {
        assert!(body.is_empty());
    }
    Reply { head, body }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_content_from_discovered_offers_over_tcp() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let private = media(&root).await;
    let movie = private.join("media/movie.mp4");
    let bytes = fs::read(&movie).unwrap();
    let size = bytes.len();
    let etag = format!("\"{}\"", digest(&bytes));
    let mut requests = script(&["ab", "cd", "ab"], 2);
    // Each authorized content lookup rechecks identity and resolves only Path.
    let lookup = |key, case| [(0, key, Ready), (2, key, case)];
    let mut reads = Vec::new();
    for _ in 0..18 {
        reads.extend(lookup('a', Ready));
    }
    reads.extend(lookup('a', Outside));
    reads.extend(lookup('a', Link));
    reads.push((3, 'a', WrongViewer));
    reads.extend(lookup('b', Withdraw));
    let first_page = script(&["ab"], 2).len();
    requests.splice(first_page..first_page, reads);
    requests.extend(lookup('d', Ready));
    let peer = source_peer::Peer::launch(private.clone(), Viewer::Alice, requests, true).await;
    let db = seed(&root, peer.addr);
    fs::write(root.join(PLAYBACK), []).unwrap();
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let launch = async |generation| {
        let worker = Generation::start(&root, generation).await;
        let (mut clock, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        clock.write_u16(peer.addr.port()).await.unwrap();
        assert_eq!(
            timeout(LIMIT, clock.read_u8()).await.unwrap().unwrap(),
            b'A'
        );
        let jwt = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        (worker, clock, jwt)
    };
    let offer = |key: &str| {
        db.query_row("SELECT offer_id FROM media_delivery_offers WHERE principal_scope=? AND json_extract(payload,'$.provider_item_id')=?",[ALICE_SCOPE,&key.repeat(32)],|r|r.get::<_,String>(0)).unwrap()
    };
    let (mut first, mut clock, jwt) = launch(1).await;
    tick(&mut clock, b'F', b'K').await;
    let a = offer("a");
    fetch(&first, &a, None, "GET", "", 401).await;
    let other = first.auth.issue("fixture-user-2", &[Scope::Read]);
    fetch(&first, &a, Some(&other), "GET", "Range: bytes=0-1\r\n", 403).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    fetch(&first, &a, Some(&write), "GET", "", 403).await;
    let full = fetch(&first, &a, Some(&jwt), "GET", "", 200).await;
    assert_eq!(full.body, bytes);
    let head = fetch(&first, &a, Some(&jwt), "HEAD", "Range: bytes=2-9\r\n", 200).await;
    for reply in [&full, &head] {
        reply.has(&format!("etag: {etag}"));
        reply.has(&format!("content-length: {size}"));
        reply.has("content-type: video/mp4");
        reply.has("cache-control: private, no-store");
        reply.has("accept-ranges: bytes");
        reply.has("x-content-type-options: nosniff");
    }
    first.retire(false).await;
    let (mut second, mut clock, jwt) = launch(2).await;
    let get =
        async |fields: &str, status| fetch(&second, &a, Some(&jwt), "GET", fields, status).await;
    for (range, span) in [
        ("2-19", 2..20),
        ("20-", 20..size),
        ("-13", size - 13..size),
        ("5-999999", 5..size),
    ] {
        let reply = get(
            &format!("Range: bytes={range}\r\nIf-Range: {etag}\r\n"),
            206,
        )
        .await;
        reply.has(&format!(
            "content-range: bytes {}-{}/{size}",
            span.start,
            span.end - 1
        ));
        reply.has(&format!("content-length: {}", span.len()));
        assert_eq!(reply.body, bytes[span]);
    }
    for invalid in ["999999-", "-0", "1-2,5-6"] {
        get(&format!("Range: bytes={invalid}\r\n"), 416)
            .await
            .has(&format!("content-range: bytes */{size}"));
    }
    for (condition, status) in [
        (format!("If-None-Match: \"a,b\", W/{etag}"), 304),
        (format!("If-Match: W/{etag}\r\nIf-None-Match: *"), 412),
        ("If-None-Match: *".into(), 304),
    ] {
        let reply = get(&format!("{condition}\r\n"), status).await;
        reply.has(&format!("etag: {etag}"));
        reply.has("cache-control: private, no-store");
    }
    assert_eq!(
        get("If-Range: \"wrong\"\r\nRange: bytes=1-5\r\n", 200)
            .await
            .body,
        bytes
    );
    assert_eq!(get(&format!("If-Match: {etag}\r\n"), 200).await.body, bytes);
    let mut changed = bytes.clone();
    changed[size - 1] ^= 1;
    fs::write(&movie, changed).unwrap();
    get("Range: bytes=0-1\r\n", 404).await;
    get("If-None-Match: *\r\n", 404).await;
    fs::write(&movie, &bytes).unwrap();
    let update_path = |hash: &str| {
        assert_eq!(db.execute("UPDATE media_delivery_offers SET payload=json_set(payload,'$.verified_readiness_evidence.destination_path_sha256',?) WHERE offer_id=?",[hash,&a]).unwrap(),1)
    };
    update_path(&digest(
        private.join("media/b.mp4").as_os_str().as_encoded_bytes(),
    ));
    get("", 404).await;
    update_path(&digest(movie.as_os_str().as_encoded_bytes()));
    let saved = private.join("saved.mp4");
    fs::rename(&movie, &saved).unwrap();
    std::os::unix::fs::symlink(private.join("outside.mp4"), &movie).unwrap();
    get("", 404).await;
    fs::rename(saved, &movie).unwrap();
    // Provider substitutions: outside path, symlink, then wrong viewer.
    get("", 404).await;
    get("", 404).await;
    get("", 404).await;
    let b = offer("b");
    fetch(&second, &b, Some(&jwt), "GET", "Range: bytes=1-3\r\n", 404).await;
    fetch(&second, &b, Some(&jwt), "GET", "", 404).await;
    tick(&mut clock, b'I', b'K').await;
    tick(&mut clock, b'I', b'K').await;
    get("", 404).await;
    let d = offer("d");
    assert_eq!(
        fetch(&second, &d, Some(&jwt), "GET", "", 200).await.body,
        bytes
    );
    db.execute("UPDATE media_offer_discovery_state SET updated_at='2026-01-01T12:05:02+00:00' WHERE principal_scope=?",[ALICE_SCOPE]).unwrap();
    fetch(&second, &d, Some(&jwt), "GET", "", 404).await;
    second.retire(false).await;
    peer.check(1);
}
