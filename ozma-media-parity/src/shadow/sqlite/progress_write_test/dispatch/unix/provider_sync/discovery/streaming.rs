// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpSocket,
};

type Client = BufReader<TcpStream>;

#[tokio::test]
async fn native_content_receiver_drop_stops_before_read_ahead() {
    let (tx, rx) = mpsc::channel(1);
    let (_stop, stop) = tokio::sync::watch::channel(false);
    let (started, mut first) = mpsc::unbounded_channel();
    let mut reads = 0;
    let produce = async {
        pump(&tx, stop, &mut None, Path::new(""), &mut None, || {
            reads += 1;
            started.send(()).unwrap();
            Ok(Some(vec![0; BLOCK]))
        })
        .await
    };
    let disconnect = async {
        first.recv().await.unwrap();
        assert_eq!(rx.len(), 1);
        drop(rx);
    };
    let (reason, ()) = timeout(LIMIT, async { tokio::join!(produce, disconnect) })
        .await
        .unwrap();
    assert_eq!(reason, b'C');
    assert_eq!(reads, 1);
}
struct Sample {
    id: String,
    jwt: String,
    bytes: Vec<u8>,
    hash: String,
}

impl Sample {
    async fn start(&self, worker: &Generation, range: bool) -> Client {
        let addr = worker.router.addr;
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(32768).unwrap();
        let mut client = BufReader::new(socket.connect(addr).await.unwrap());
        let size = self.bytes.len();
        let fields = if range {
            format!(
                "Range: bytes=37-{}\r\nIf-Range: \"{}\"\r\n",
                size - 18,
                self.hash
            )
        } else {
            String::new()
        };
        let request=format!("GET /api/v1/media/offers/{}/content HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n{fields}\r\n",self.id.replace(':',"%3A"),self.jwt);
        client.write_all(request.as_bytes()).await.unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(client.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
        }
        hls::contained(head.as_bytes(), Some(&self.jwt));
        assert!(contained(head.as_bytes()));
        assert_eq!(
            head.split_whitespace().nth(1),
            Some(if range { "206" } else { "200" })
        );
        let reply = Reply { head, body: vec![] };
        reply.has(&format!("etag: \"{}\"", self.hash));
        reply.has("cache-control: private, no-store");
        reply.has(&format!(
            "content-length: {}",
            if range { size - 54 } else { size }
        ));
        if range {
            reply.has(&format!("content-range: bytes 37-{}/{size}", size - 18));
        }
        client
    }

    async fn complete(&self, worker: &Generation, range: bool) {
        let log = worker.root.join(LOG);
        fs::write(&log, []).unwrap();
        let mut client = self.start(worker, range).await;
        let expected = if range {
            &self.bytes[37..self.bytes.len() - 17]
        } else {
            &self.bytes[..]
        };
        let blocks = expected.len().div_ceil(BLOCK);
        let mut chunk = [0; 8192];
        client.read_exact(&mut chunk).await.unwrap();
        assert!(chunk == expected[..chunk.len()]);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!((1..blocks).contains(&fs::metadata(&log).unwrap().len().try_into().unwrap()));
        for part in expected[chunk.len()..].chunks(chunk.len()) {
            client.read_exact(&mut chunk[..part.len()]).await.unwrap();
            assert!(part == &chunk[..part.len()]);
        }
        assert_eq!(client.read(&mut chunk).await.unwrap(), 0);
        assert_eq!(fs::read(&log).unwrap(), vec![b'.'; blocks]);
    }

    async fn paused(&self, worker: &Generation) -> (Client, UnixStream) {
        fs::write(worker.root.join(LOG), []).unwrap();
        let path = worker.root.join(GATE);
        let listener = UnixListener::bind(&path).unwrap();
        let mut client = self.start(worker, true).await;
        let mut bytes = vec![0; BLOCK];
        client.read_exact(&mut bytes).await.unwrap();
        assert!(bytes == self.bytes[37..37 + BLOCK]);
        let (gate, _) = listener.accept().await.unwrap();
        fs::remove_file(path).unwrap();
        (client, gate)
    }
}

async fn truncated(root: &Path, (mut client, mut gate): (Client, UnixStream), reason: u8) {
    if reason == b'R' {
        gate.write_u8(1).await.unwrap();
    }
    assert_eq!(gate.read_u8().await.unwrap(), reason);
    assert_eq!(fs::read(root.join(LOG)).unwrap(), b".");
    assert!(matches!(
        client.read_u8().await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_multiblock_content_over_tcp() {
    timeout(Duration::from_secs(90), exercise()).await.unwrap();
}

async fn exercise() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let private = media(&root).await;
    let path = private.join("media/movie.mp4");
    // Append a bounded MP4 free box with distinct bytes across block boundaries.
    let mut bytes = fs::read(&path).unwrap();
    let extra = 6 * MIB + 113;
    bytes.extend((extra as u32).to_be_bytes());
    bytes.extend(b"free");
    bytes.extend((8..extra).map(|i| ((i * 31 + i / BLOCK) % 251) as u8));
    fs::write(&path, &bytes).unwrap();
    let mut requests = script(&["ab"], 1);
    // Tamper, full, revision, four epochs, expiry, withdrawal, file change,
    // disconnect, recovery range and retirement. No provider calls per block.
    for _ in 0..13 {
        requests.extend([(0, 'a', Ready), (2, 'a', Ready)]);
    }
    let peer = source_peer::Peer::launch(private, Viewer::Alice, requests, true).await;
    let db = seed(&root, peer.addr);
    fs::write(root.join(PLAYBACK), []).unwrap();
    let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
    let mut worker = Generation::start(&root, 1).await;
    let (mut clock, _) = listener.accept().await.unwrap();
    clock.write_u16(peer.addr.port()).await.unwrap();
    assert_eq!(clock.read_u8().await.unwrap(), b'A');
    tick(&mut clock, b'F', b'K').await;
    let item = "a".repeat(32);
    let (id,revision):(String,String)=db.query_row("SELECT offer_id,json_extract(payload,'$.source_revision') FROM media_delivery_offers WHERE principal_scope=? AND json_extract(payload,'$.provider_item_id')=?",[ALICE_SCOPE,&item],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    let sample = Sample {
        id,
        jwt: worker.auth.issue("fixture-user-1", &[Scope::Read]),
        hash: digest(&bytes),
        bytes,
    };
    let change = |flip| {
        let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
        let offset = sample.bytes.len() - 1;
        f.write_all_at(&[sample.bytes[offset] ^ flip], offset as u64)
            .unwrap();
    };
    change(1);
    fetch(
        &worker,
        &sample.id,
        Some(&sample.jwt),
        "GET",
        "Range: bytes=0-131071\r\n",
        404,
    )
    .await;
    change(0);
    sample.complete(&worker, false).await;
    let set_revision = |rev: &str| {
        assert_eq!(db.execute("UPDATE provider_media_items SET source_revision=? WHERE principal_scope=? AND provider_item_id=?",[rev,ALICE_SCOPE,&item]).unwrap(),1)
    };
    let paused = sample.paused(&worker).await;
    set_revision(&"f".repeat(64));
    truncated(&root, paused, b'R').await;
    set_revision(&revision);
    for (_, _, dir) in STORES {
        let paused = sample.paused(&worker).await;
        let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
        let prior = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        truncated(&root, paused, b'R').await;
        fs::write(epoch, prior).unwrap();
    }
    let at = |time: &str| {
        assert_eq!(
            db.execute(
                "UPDATE media_offer_discovery_state SET updated_at=? WHERE principal_scope=?",
                [time, ALICE_SCOPE]
            )
            .unwrap(),
            1
        )
    };
    let paused = sample.paused(&worker).await;
    at("2026-01-01T12:05:01+00:00");
    truncated(&root, paused, b'R').await;
    at("2026-01-01T12:00:01+00:00");
    let revoke = |time: Option<&str>| {
        assert_eq!(
            db.execute(
                "UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND offer_id=?",
                params![time, ALICE_SCOPE, sample.id]
            )
            .unwrap(),
            1
        )
    };
    let paused = sample.paused(&worker).await;
    revoke(Some(NOW));
    truncated(&root, paused, b'R').await;
    revoke(None);
    let paused = sample.paused(&worker).await;
    change(1);
    truncated(&root, paused, b'R').await;
    change(0);
    let (client, mut gate) = sample.paused(&worker).await;
    drop(client);
    gate.write_u8(1).await.unwrap();
    assert_eq!(timeout(LIMIT, gate.read_u8()).await.unwrap().unwrap(), b'C');
    let sent = fs::metadata(root.join(LOG)).unwrap().len();
    assert!(
        (1..=8).contains(&sent),
        "disconnect after one block produced {sent} blocks"
    );
    sample.complete(&worker, true).await;
    let paused = sample.paused(&worker).await;
    worker.retire(false).await;
    truncated(&root, paused, b'S').await;
    peer.check(1);
}
