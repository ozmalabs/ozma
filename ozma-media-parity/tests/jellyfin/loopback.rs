use super::*;
use async_trait::async_trait;
use ozma_capability::{
    capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse, ResponseBody},
    edge::{Anonymous, Edge},
    host::{Host, HostConfig, NoCoreService},
    manifest::ManifestDocument,
    set::RoutePolicy,
    signing::{sign_with_seed, ManifestKey, ManifestVerifier},
};
use ozma_media_parity::jellyfin::BLOCK;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    sync::oneshot,
    time::timeout,
};

#[derive(Deserialize)]
struct State {
    users: Vec<String>,
    viewer: String,
    scope: String,
    item: String,
    login: String,
    ticket: String,
    extra: String,
    digest: String,
}

struct Worker {
    stream: DirectStream,
    state: State,
    // Test-only rendezvous: the next request must wait for the socket reader
    // before checking the second block. No HTTP input can install a gate.
    gate: Mutex<Option<mpsc::Receiver<()>>>,
    sent: Arc<AtomicUsize>,
}

#[async_trait]
impl Capability for Worker {
    async fn http(&self, request: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
        let mut headers = request.headers;
        let mut ticket = None;
        for credential in request.context.credentials.unwrap_or_default() {
            if credential.name == "api_key" {
                ticket = Some(credential.value);
            } else {
                headers.push((credential.name, credential.value));
            }
        }
        let gate = self.gate.lock().unwrap().take();
        let sent = self.sent.clone();
        let stream = self.stream.clone();
        let users = self.state.users.clone();
        let viewer = self.state.viewer.clone();
        let scope = self.state.scope.clone();
        let (head, rx) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let catalog = Catalog {
                viewer: &viewer,
                scope: &scope,
                users: &users,
            };
            let Ok((response, transfer)) =
                stream.begin(&catalog, &request.path, ticket.as_deref(), &headers)
            else {
                return;
            };
            let mut reply = HttpResponse::new(response.status, response.body);
            reply.headers = response.headers.into_iter().collect();
            let Some(mut transfer) = transfer else {
                let _ = head.send(reply);
                return;
            };
            let (tx, body) = tokio::sync::mpsc::channel(1);
            reply.body = ResponseBody::Stream(body);
            if head.send(reply).is_err() {
                return;
            }
            let mut gate = gate;
            // Closing short of the declared length aborts the HTTP body.
            while !tx.is_closed() {
                let Ok(Some(block)) = transfer.next_block() else {
                    break;
                };
                if tx.blocking_send(block.into()).is_err() {
                    break;
                }
                sent.fetch_add(1, Ordering::SeqCst);
                if let Some(wait) = gate.take() {
                    if wait.recv_timeout(Duration::from_secs(10)).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(rx
            .await
            .unwrap_or_else(|_| HttpResponse::new(503, Vec::new())))
    }
}

async fn router(worker: Arc<Worker>) -> axum::Router {
    let media: Value =
        serde_json::from_str(include_str!("../../../capabilities/media/manifest.json")).unwrap();
    let routes=[("canonical",""),("emby","/emby")].map(|(id,prefix)|{
        let path=format!("{prefix}/Videos/{{item_id}}/stream");
        let route=media["manifest"]["routes"].as_array().unwrap().iter().find(|r|r["path"]==path).unwrap();
        json!({"id":id,"path":path,"methods":["GET"],"kind":"http","auth":"none","credential":route["credential"]})
    });
    let mut doc = ManifestDocument::from_value(json!({
        "schema":"org.ozma.controller-capability/1",
        "manifest":{"id":"probe","version":"1.0.0","contract":{"major":1,"minor":6},
        "implementation":"rust-inproc","origin":{"kind":"in-tree"},"entrypoint":"probe",
        "provides":[{"contract":"org.ozma.controller.probe","major":1,"minor":0}],
        "requires":[],"resources":[],"routes":routes,"events":{"publish":[],"subscribe":[]},
        "dispatch":{"template":{"id":"controller.probe","revision":"1"},"instance_key":"singleton"},
        "lifecycle":{"health_timeout_ms":2000,"drain_timeout_ms":500}},
        "signatures":[{"algorithm":"ed25519","key_id":"placeholder","signature":"00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    let public_key = sign_with_seed(&mut doc, "ml-dsa-65", "probe-test", &[42; 32]).unwrap();
    let verifier = ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: "probe-test".into(),
        public_key,
    }])
    .unwrap();
    let mut config = HostConfig::new(ozma_controller::legacy::media_abi16_descriptor());
    config.stream_window = 2;
    config.route_policy = RoutePolicy::from_value(
        &json!({"unauthenticated":{"probe":{}},"credential_routes":{"probe":["canonical","emby"]}}),
    )
    .unwrap();
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    let ticket = host.admit(&doc).unwrap();
    host.attach_in_process_at(&ticket, worker, 6);
    host.activate(&ticket).await.unwrap();
    Edge::new(host, Arc::new(Anonymous)).router()
}

type Reader = tokio::io::BufReader<TcpStream>;
async fn request(addr: SocketAddr, path: &str, headers: &str, status: u16) -> (Reader, String) {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(32768).unwrap();
    let mut client = Reader::new(socket.connect(addr).await.unwrap());
    client
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{headers}\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(client.read_line(&mut head).await.unwrap() > 0 && head.len() < 8192);
    }
    assert!(
        head.starts_with(&format!("HTTP/1.1 {status} ")),
        "unexpected status: {:?}",
        head.split_whitespace().nth(1)
    );
    (client, head.to_ascii_lowercase())
}

async fn interrupted(worker: &Worker, addr: SocketAddr, path: &str, change: impl FnOnce()) {
    let (resume, gate) = mpsc::channel();
    *worker.gate.lock().unwrap() = Some(gate);
    let before = worker.sent.load(Ordering::SeqCst);
    let (mut client, head) = request(addr, path, "Range: bytes=0-196607\r\n", 206).await;
    assert!(head.contains("content-length: 196608\r\n"));
    let mut first = vec![1; BLOCK];
    client.read_exact(&mut first).await.unwrap();
    assert!(first.iter().all(|&b| b == 0));
    change();
    resume.send(()).unwrap();
    match client.read_u8().await {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ) => {}
        _ => panic!("expected a truncated response after one block"),
    }
    assert_eq!(worker.sent.load(Ordering::SeqCst) - before, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_stream() {
    let dir = env::temp_dir().join(format!(
        "jf-http-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root = PrivateDir(dir);
    let out = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
            "loopback",
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", &root.0)
        .env("TMPDIR", &root.0)
        .current_dir(&root.0)
        .output()
        .unwrap();
    assert!(out.status.success());
    let worker = Arc::new(Worker {
        stream: DirectStream::open(&root.0).unwrap(),
        state: serde_json::from_slice(&out.stdout).unwrap(),
        gate: Mutex::new(None),
        sent: Arc::default(),
    });
    let app = router(worker.clone()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    timeout(Duration::from_secs(40), exercise(&worker, addr, &root.0))
        .await
        .unwrap();
    server.abort();
    let _ = server.await;
}

async fn exercise(worker: &Worker, addr: SocketAddr, root: &std::path::Path) {
    let state = &worker.state;
    let plain = format!("/Videos/{}/stream", state.item);
    let ticket = format!("{plain}?api_key={}", state.ticket);
    let login = format!("Authorization: MediaBrowser Token=\"{}\"\r\n", state.login);
    for prefix in ["", "/emby"] {
        let path = format!("{prefix}{plain}?api_key=invalid");
        request(
            addr,
            &path,
            &format!("{login}X-Emby-Token: invalid\r\n"),
            401,
        )
        .await;
        let (mut client, head) = request(
            addr,
            &path,
            &format!("{login}Range: bytes=65534-65538\r\n"),
            206,
        )
        .await;
        assert!(head.contains("content-range: bytes 65534-65538/8388608\r\n"));
        assert!(head.contains(&format!("etag: \"{}\"\r\n", state.digest)));
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, [0, 0, 1, 1, 1]);
        request(
            addr,
            &format!("{prefix}{ticket}"),
            "Range: bytes=8388608-\r\n",
            416,
        )
        .await;
    }
    let before = worker.sent.load(Ordering::SeqCst);
    let (mut client, head) = request(addr, &ticket, "X-Emby-Token: invalid\r\n", 200).await;
    assert!(head.contains("content-length: 8388608\r\n"));
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!((1..128).contains(&(worker.sent.load(Ordering::SeqCst) - before)));
    let mut hash = Sha256::new();
    let mut chunk = [0; 8192];
    loop {
        let n = client.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        hash.update(&chunk[..n]);
    }
    assert_eq!(format!("{:x}", hash.finalize()), state.digest);
    assert_eq!(worker.sent.load(Ordering::SeqCst) - before, 128);
    let sample = root.join("source/sample.mp4");
    let overwrite = |byte: u8| {
        use std::os::unix::fs::FileExt;
        fs::OpenOptions::new()
            .write(true)
            .open(&sample)
            .unwrap()
            .write_all_at(&[byte], BLOCK as u64)
            .unwrap();
    };
    interrupted(worker, addr, &ticket, || overwrite(9)).await;
    request(addr, &ticket, "", 404).await;
    overwrite(1);
    let extra = format!("{plain}?api_key={}", state.extra);
    interrupted(worker, addr, &extra, || {
        let db = Connection::open(root.join("compat.sqlite")).unwrap();
        let hash = format!("{:x}", Sha256::digest(state.extra.as_bytes()));
        let changed = db
            .execute(
                "UPDATE compat_stream_tickets SET revoked_at=1 WHERE ticket_hash=?",
                [hash],
            )
            .unwrap();
        assert_eq!(changed, 1);
    })
    .await;
    request(addr, &extra, "", 401).await;
    interrupted(worker, addr, &format!("/emby{ticket}"), || {
        let db = Connection::open(root.join("catalog.sqlite")).unwrap();
        let changed = db.execute(
            "UPDATE media_offer_grants SET revoked_at='2000-01-01T00:00:00+00:00' WHERE grant_id='grant'", [],
        ).unwrap();
        assert_eq!(changed,1);
    }).await;
    request(addr, &ticket, "", 403).await;
    request(addr, &plain, &login, 404).await;
}
