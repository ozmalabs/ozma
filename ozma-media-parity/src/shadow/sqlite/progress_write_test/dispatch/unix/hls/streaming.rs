// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Deterministic first-block boundary across the Unix child and real TCP client.
use super::*;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UnixListener, UnixStream},
};

const SOCKET: &str = "block.sock";

// Test rendezvous only. Never accept a pause flag or path from HTTP.
pub(super) async fn barrier(root: &Path) -> Option<UnixStream> {
    let path = root.join(SOCKET);
    if !path.exists() {
        return None;
    }
    Some(UnixStream::connect(path).await.unwrap())
}

#[tokio::test]
async fn dropped_response_receiver_stops_before_another_read() {
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(Bytes::from_static(b"first")).unwrap();
    let producer = pump_blocks(&tx, || panic!("read past the bounded channel"));
    tokio::pin!(producer);
    tokio::select! {
        biased;
        _ = &mut producer => panic!("producer should be backpressured"),
        _ = std::future::ready(()) => (),
    }
    assert_eq!(rx.recv().await.unwrap(), &b"first"[..]);
    drop(rx);
    assert_eq!(timeout(LIMIT, producer).await.unwrap(), b'c');
}

async fn first(worker: &Generation, token: &str) -> (BufReader<TcpStream>, UnixStream) {
    let path = worker.root.join(SOCKET);
    let listener = UnixListener::bind(&path).unwrap();
    let addr = worker.router.addr;
    let mut client = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {HLS}{SESSION}/{} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nCookie: ozma_session=private-cookie\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n\r\n", ASSETS[2]);
    client.write_all(request.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(client);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).await.unwrap() > 0 && headers.len() < 8192);
    }
    contained(headers.as_bytes(), Some(token));
    assert!(headers.starts_with("HTTP/1.1 200 "));
    let expected = fs::read(worker.root.join("hls").join(SESSION).join(ASSETS[2])).unwrap();
    assert!(expected.len() > BLOCK * 4);
    assert!(headers
        .to_ascii_lowercase()
        .contains(&format!("content-length: {}\r\n", expected.len())));
    let mut block = vec![0; BLOCK];
    reader.read_exact(&mut block).await.unwrap();
    contained(&block, Some(token));
    assert!(block == expected[..BLOCK]);
    let (barrier, _) = listener.accept().await.unwrap();
    fs::remove_file(path).unwrap();
    (reader, barrier)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_and_disconnect_after_first_block() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut worker = Generation::start(&root, 1).await;
    let token = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let (mut reader, mut gate) = timeout(LIMIT, first(&worker, &token)).await.unwrap();
    let index = ManuallyDrop::new(Scratch(root.join("index"))).open();
    let revoke = |at: Option<&str>| {
        assert_eq!(index.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND (offer_id,grant_id) IN
            (SELECT offer_id,grant_id FROM media_hls_sessions WHERE session_id=?)",rusqlite::params![at,SCOPE,SESSION]).unwrap(),1);
    };
    revoke(Some("2020-01-01T00:00:00+00:00"));
    gate.write_u8(1).await.unwrap();
    assert_eq!(timeout(LIMIT, gate.read_u8()).await.unwrap().unwrap(), b'r');
    let err = timeout(LIMIT, reader.read_u8()).await.unwrap().unwrap_err();
    assert!(matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
    assert_eq!(get(&worker, ASSETS[2], Some(&token)).await.0, 404);
    revoke(None);

    let (client, mut gate) = timeout(LIMIT, first(&worker, &token)).await.unwrap();
    drop(client);
    gate.write_u8(1).await.unwrap();
    // The Host can acknowledge discarded chunks. A disconnected HTTP consumer
    // must not strand the bounded producer or poison the following exchange.
    let outcome = timeout(LIMIT, gate.read_u8()).await.unwrap().unwrap();
    assert!(matches!(outcome, b'c' | b'd'));
    delivered(&worker, &token).await;
    // Retire with a response still open. No second block is released by the
    // rendezvous: the worker must shut down the producer during drain.
    let (mut pending, mut gate) = timeout(LIMIT, first(&worker, &token)).await.unwrap();
    worker.retire(false).await;
    let err = timeout(LIMIT, pending.read_u8())
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
    assert_eq!(timeout(LIMIT, gate.read_u8()).await.unwrap().unwrap(), b's');
    assert_eq!(get(&worker, ASSETS[2], Some(&token)).await.0, 503);
}
