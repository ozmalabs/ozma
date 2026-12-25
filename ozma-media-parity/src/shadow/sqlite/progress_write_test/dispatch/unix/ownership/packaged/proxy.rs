// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One front listener; one request per connection, fixed loopback backend.
use super::*;
use tokio::{
    io::{copy_bidirectional, AsyncReadExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::JoinSet,
};

const UNAVAILABLE: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Length: 8\r\n\r\ndraining";

enum Control {
    Open(oneshot::Sender<()>),
    Barrier(oneshot::Sender<()>, oneshot::Sender<()>),
    Drain(oneshot::Sender<usize>, oneshot::Sender<()>),
    Stop,
}

pub(super) struct Front {
    pub(super) addr: SocketAddr,
    control: mpsc::Sender<Control>,
    task: tokio::task::JoinHandle<(Vec<usize>, usize)>,
}

// Only the accept loop changes admission. A closed gate has no upstream
// socket, request queue or replay path, even while older requests finish.
async fn run(
    listener: TcpListener,
    backend: SocketAddr,
    mut rx: mpsc::Receiver<Control>,
) -> (Vec<usize>, usize) {
    let mut active = JoinSet::new();
    let mut refused = JoinSet::new();
    let mut open = false;
    let mut barrier = None;
    let mut drained: Option<oneshot::Sender<()>> = None;
    let (mut forwarded, mut denied) = (Vec::new(), 0);
    loop {
        if active.is_empty() {
            if let Some(done) = drained.take() {
                done.send(()).unwrap();
            }
        }
        tokio::select! {
            Some(result) = active.join_next() => result.unwrap(),
            Some(result) = refused.join_next() => result.unwrap(),
            command = rx.recv() => match command {
                Some(Control::Open(ack)) => {
                    assert!(!open && active.is_empty() && drained.is_none());
                    forwarded.push(0);
                    open = true;
                    ack.send(()).unwrap();
                }
                Some(Control::Barrier(armed, ack)) => {
                    assert!(open && barrier.is_none());
                    barrier = Some(ack);
                    armed.send(()).unwrap();
                }
                Some(Control::Drain(ack, done)) => {
                    assert!(open && barrier.is_none());
                    open = false;
                    ack.send(active.len()).unwrap();
                    drained = Some(done);
                }
                Some(Control::Stop) => {
                    assert!(!open && active.is_empty());
                    while let Some(result) = refused.join_next().await { result.unwrap(); }
                    return (forwarded, denied);
                }
                None => return (forwarded, denied),
            },
            incoming = listener.accept() => {
                let (mut socket, peer) = incoming.unwrap();
                assert!(peer.ip().is_loopback());
                if open {
                    *forwarded.last_mut().unwrap() += 1;
                    let ready = barrier.take();
                    active.spawn(async move {
                        timeout(LIMIT, async {
                            let mut owner = TcpStream::connect(backend).await.unwrap();
                            if let Some(ready) = ready { ready.send(()).unwrap(); }
                            copy_bidirectional(&mut socket, &mut owner).await.unwrap();
                        }).await.unwrap();
                    });
                } else {
                    denied += 1;
                    refused.spawn(async move {
                        timeout(Duration::from_secs(2), async {
                            assert_eq!(socket.peek(&mut [0]).await.unwrap(), 1);
                            socket.write_all(UNAVAILABLE).await.unwrap();
                            socket.shutdown().await.unwrap();
                            // Discard only after replying, avoiding a reset for unread bytes.
                            let _ = tokio::io::copy(&mut socket.take(8192), &mut tokio::io::sink()).await;
                        }).await.unwrap();
                    });
                }
            }
        }
    }
}

impl Front {
    pub(super) async fn start(backend: SocketAddr) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert_ne!(addr, backend);
        let (control, rx) = mpsc::channel(1);
        let task = tokio::spawn(run(listener, backend, rx));
        Self {
            addr,
            control,
            task,
        }
    }

    async fn drain(&self) -> (usize, oneshot::Receiver<()>) {
        let (ack, count) = oneshot::channel();
        let (done, idle) = oneshot::channel();
        self.control.send(Control::Drain(ack, done)).await.unwrap();
        (count.await.unwrap(), idle)
    }

    pub(super) async fn drain_idle(&self) {
        timeout(LIMIT, self.drain().await.1).await.unwrap().unwrap();
    }

    pub(super) async fn finish(self, summary: Value) {
        self.control.send(Control::Stop).await.unwrap();
        let (mut forwarded, denied) = self.task.await.unwrap();
        assert_eq!(denied, 8);
        // Two extra admitted GETs deliberately span the drain boundaries.
        assert_eq!(forwarded.len(), 3);
        forwarded[0] -= 1;
        forwarded[1] -= 1;
        assert_eq!(summary["admitted"], json!(forwarded));
        assert_eq!(
            summary["requests"],
            forwarded.iter().sum::<usize>() + denied
        );
        assert_eq!(
            TcpStream::connect(self.addr).await.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }
}

impl Session {
    pub(super) async fn admit(&self) {
        if let Some(front) = &self.proxy {
            let (ack, ready) = oneshot::channel();
            front.control.send(Control::Open(ack)).await.unwrap();
            ready.await.unwrap();
        }
    }

    pub(super) async fn gap(&mut self) {
        if self.proxy.is_some() {
            timeout(Duration::from_secs(3), self.request(json!({"turn":"gap"})))
                .await
                .unwrap();
        }
    }

    pub(super) async fn quiesce(&mut self, state: &Value) {
        let Some(front) = &self.proxy else { return };
        let (ack, ready) = oneshot::channel();
        let (armed, installed) = oneshot::channel();
        front
            .control
            .send(Control::Barrier(armed, ack))
            .await
            .unwrap();
        installed.await.unwrap();
        let mut socket = TcpStream::connect(front.addr).await.unwrap();
        // Hold the terminating CRLF until the gate has rejected fresh work.
        let request = format!(
            "GET /Users/Me HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nX-Emby-Token: {}\r\n",
            front.addr,
            state["login"].as_str().unwrap()
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        ready.await.unwrap();
        let (count, mut idle) = front.drain().await;
        assert!(count >= 1);
        self.gap().await;
        assert_eq!(idle.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        socket.write_all(b"\r\n").await.unwrap();
        let mut response = Vec::new();
        socket.take(65536).read_to_end(&mut response).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200 "));
        assert!(response
            .windows(b"fixture-user-1".len())
            .any(|s| s == b"fixture-user-1"));
        timeout(LIMIT, idle).await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_persistent_listener() {
    timeout(
        Duration::from_secs(100),
        handoff(&capture_fixture(), "packaged", true),
    )
    .await
    .unwrap();
}
