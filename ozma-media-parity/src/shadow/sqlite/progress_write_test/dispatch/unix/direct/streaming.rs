// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Stream a verified local range over the same transport as the small corpus.
use super::*;
use crate::jellyfin::BLOCK;
use ozma_capability::capability::ResponseBody;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{TcpSocket, TcpStream, UnixListener, UnixStream},
    sync::{mpsc, oneshot},
};

const GATE: &str = "direct.sock";
const COUNT: &str = "direct-blocks";

pub(super) async fn serve(
    worker: &Writer,
    cx: &Cx,
    path: String,
    ticket: Option<String>,
    headers: Vec<(String, String)>,
) -> Option<HttpResponse> {
    let (head, response) = oneshot::channel();
    let owner = worker.clone();
    let cx = cx.clone();
    worker.streams.spawn(move |mut stop| async move {
        let users = ["alice".into(), "bob".into()];
        let catalog = Catalog {viewer:"alice",scope:SCOPE,users:&users};
        let Some(source) = owner.direct.get() else { return };
        let Ok((response, transfer)) = source.begin(&catalog, &path, ticket.as_deref(), &headers) else {return};
        if !bound(&owner,&cx) {return;}
        let mut reply = HttpResponse::new(response.status, response.body);
        reply.headers = response.headers.into_iter().collect();
        let Some(mut transfer) = transfer else {
            let _ = head.send(reply);
            return;
        };
        let (tx, rx) = mpsc::channel(1);
        reply.body = ResponseBody::Stream(rx);
        let mut head = Some((head,reply));
        let mut gate = None;
        let count = owner.root.join(COUNT);
        let mut log = count.exists().then(|| fs::OpenOptions::new().append(true).open(count).unwrap());
        // Reserve before reading. The borrowed Transfer retains the original
        // source descriptor and binding for the lifetime of this task.
        let finished = tokio::select! {
            biased;
            _ = stop.changed() => b'S',
            _ = tx.closed() => b'C',
            result = async {
                loop {
                    let Ok(slot) = tx.reserve().await else {break b'C'};
                    if !bound(&owner,&cx) {break b'R'}
                    let bytes = match transfer.next_block() {
                        Ok(Some(block)) => block,
                        Ok(None) => break b'D',
                        Err(_) => break b'R',
                    };
                    if !bound(&owner,&cx) {break b'R'}
                    slot.send(bytes.into());
                    if let Some(log) = &mut log {log.write_all(b".").unwrap();}
                    if let Some((head,reply)) = head.take() {
                        if head.send(reply).is_err() {break b'C'}
                        // Private rendezvous only; no HTTP field enables it.
                        let path = owner.root.join(GATE);
                        if path.exists() {
                            gate = Some(UnixStream::connect(path).await.unwrap());
                            assert_eq!(timeout(LIMIT,gate.as_mut().unwrap().read_u8()).await.unwrap().unwrap(),1);
                        }
                    }
                }
            } => result,
        };
        drop(transfer);
        drop(tx);
        if let Some(mut gate) = gate {gate.write_u8(finished).await.unwrap();}
    });
    response.await.ok()
}

struct Sample {
    item: String,
    bytes: Vec<u8>,
    digest: String,
}

type Reader = BufReader<TcpStream>;

impl Sample {
    async fn request(
        &self,
        generation: &Generation,
        prefix: &str,
        ticket: &str,
        status: u16,
    ) -> Reader {
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(32768).unwrap();
        let addr = generation.router.addr;
        let mut reader = BufReader::new(socket.connect(addr).await.unwrap());
        let end = self.bytes.len() - 18;
        let request = format!("GET {prefix}/Videos/{}/stream?api_key={ticket} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nRange: bytes=37-{end}\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n\r\n",self.item);
        reader.write_all(request.as_bytes()).await.unwrap();
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
        }
        hls::contained(head.as_bytes(), Some(ticket));
        assert_eq!(
            head.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            status
        );
        if status == 206 {
            for expected in [
                format!("content-range: bytes 37-{end}/{}", self.bytes.len()),
                format!("content-length: {}", end + 1 - 37),
                format!("etag: \"{}\"", self.digest),
                "content-type: video/mp4".into(),
                "cache-control: private, no-store".into(),
                "x-content-type-options: nosniff".into(),
            ] {
                assert!(
                    head.lines()
                        .any(|line| line.eq_ignore_ascii_case(&expected)),
                    "missing {expected}"
                );
            }
        }
        reader
    }

    async fn slow(&self, worker: &Generation, prefix: &str, ticket: &str) {
        let log = worker.root.join(COUNT);
        fs::write(&log, []).unwrap();
        let expected = &self.bytes[37..self.bytes.len() - 17];
        let blocks = expected.len().div_ceil(BLOCK);
        let mut reader = self.request(worker, prefix, ticket, 206).await;
        // Withhold socket reads. The transport window must not allow the
        // producer to enqueue the entire range behind this slow consumer.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!((1..blocks).contains(&fs::read(&log).unwrap().len()));
        let mut chunk = [0; 8192];
        for bytes in expected.chunks(chunk.len()) {
            reader.read_exact(&mut chunk[..bytes.len()]).await.unwrap();
            assert!(bytes == &chunk[..bytes.len()]);
        }
        assert_eq!(reader.read(&mut chunk).await.unwrap(), 0);
        assert_eq!(fs::read(&log).unwrap(), vec![b'.'; blocks]);
        fs::remove_file(log).unwrap();
    }

    async fn paused(
        &self,
        worker: &Generation,
        prefix: &str,
        ticket: &str,
    ) -> (Reader, UnixStream) {
        let path = worker.root.join(GATE);
        let listener = UnixListener::bind(&path).unwrap();
        let mut reader = self.request(worker, prefix, ticket, 206).await;
        let mut first = vec![0; BLOCK];
        reader.read_exact(&mut first).await.unwrap();
        assert!(first == self.bytes[37..37 + BLOCK]);
        let (gate, _) = listener.accept().await.unwrap();
        fs::remove_file(path).unwrap();
        (reader, gate)
    }
}

async fn truncated(mut reader: Reader, mut gate: UnixStream, reason: u8) {
    if reason == b'R' {
        gate.write_u8(1).await.unwrap();
    }
    assert_eq!(gate.read_u8().await.unwrap(), reason);
    let error = reader.read_u8().await.unwrap_err();
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_direct_stream_rechecks_each_alias_and_drains() {
    let (scratch, _trace) = workspace_with_source(&capture_fixture(), true);
    let root = scratch.0.canonicalize().unwrap();
    let (item, login, _, mut alice, _) = logins(&root);
    let bytes = fs::read(root.join("compat/source/sample.mp4")).unwrap();
    let sample = Sample {
        item,
        digest: format!("{:x}", Sha256::digest(&bytes)),
        bytes,
    };
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let revoke = |at: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND grant_id='direct-grant'",rusqlite::params![at,SCOPE]).unwrap(),1);
    };
    let mut log = Vec::new();
    for (generation, prefix, alias) in [(1, "", b'C'), (2, "/emby", b'E')] {
        let mut worker = Generation::with_profile(&root, generation, ErrorProfile::A4)
            .await
            .unwrap();
        let ticket = alice
            .issue_ticket(&login, &sample.item, "direct", "direct-grant", 600)
            .unwrap();
        timeout(Duration::from_secs(60), async {
            sample.slow(&worker, prefix, &ticket).await;
            let (reader, gate) = sample.paused(&worker, prefix, &ticket).await;
            revoke(Some("2020-01-01T00:00:00+00:00"));
            truncated(reader, gate, b'R').await;
            sample.request(&worker, prefix, &ticket, 403).await;
            revoke(None);
            let (reader, gate) = sample.paused(&worker, prefix, &ticket).await;
            assert!(alice.revoke_ticket(&ticket).unwrap());
            truncated(reader, gate, b'R').await;
            sample.request(&worker, prefix, &ticket, 401).await;
            let fresh = alice
                .issue_ticket(&login, &sample.item, "direct", "direct-grant", 600)
                .unwrap();
            let (reader, gate) = sample.paused(&worker, prefix, &fresh).await;
            worker.retire(false).await;
            truncated(reader, gate, b'S').await;
            sample.request(&worker, prefix, &fresh, 503).await;
        })
        .await
        .unwrap();
        log.extend([alias, 1].repeat(6));
        assert_eq!(fs::read(root.join(LOG)).unwrap(), log);
    }
}
