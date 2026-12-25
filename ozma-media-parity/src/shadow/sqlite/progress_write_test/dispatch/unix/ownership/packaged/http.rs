// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Uvicorn terminates the persistent client connection independently of owners.
use super::*;

pub(super) struct Front {
    pub(super) addr: SocketAddr,
    child: tokio::process::Child,
    replies: BufReader<tokio::process::ChildStdout>,
}

impl Front {
    pub(super) async fn start(root: &Path, backend: SocketAddr) -> Self {
        Self::bind(root, backend, 0).await
    }

    async fn bind(root: &Path, backend: SocketAddr, port: u16) -> Self {
        let mut child = command(root, "scripts/packaged_http_front.py")
            .arg(backend.port().to_string())
            .arg(port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut replies = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        replies.read_line(&mut line).await.unwrap();
        let port: u16 = serde_json::from_str(&line).unwrap();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        assert_ne!(addr, backend);
        Self {
            addr,
            child,
            replies,
        }
    }

    pub(super) async fn control(&mut self, command: &str) -> Value {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{command}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        timeout(LIMIT, self.replies.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    pub(super) async fn finish(mut self, summary: Value) {
        self.verify(summary, json!([899, 875, 900]), 8).await;
    }

    pub(super) async fn finish_reconnect(
        mut self,
        mut summary: Value,
        first: Value,
        owners: usize,
    ) {
        let counts = summary["admitted"].as_array().unwrap();
        assert_eq!(counts.len(), owners);
        assert_eq!(first["forwarded"], json!(&counts[..2]));
        summary["admitted"] = json!(&counts[2..]);
        summary["requests"] =
            json!(summary["requests"].as_u64().unwrap() - first["requests"].as_u64().unwrap());
        self.verify(summary, json!([]), 4).await;
    }

    pub(super) async fn verify(&mut self, summary: Value, writes: Value, denied: usize) {
        let stats = self.control("stop").await;
        assert!(self.child.wait().await.unwrap().success());
        assert_eq!(stats["peer"][0], "127.0.0.1");
        assert_eq!(stats["peer"], summary["peer"]);
        assert_eq!(stats["requests"], summary["requests"]);
        assert_eq!(stats["forwarded"], summary["admitted"]);
        assert_eq!(stats["writes"], writes);
        assert_eq!(stats["denied"], denied);
        assert_eq!(
            tokio::net::TcpStream::connect(self.addr)
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }
}

pub(super) async fn interrupt_front(
    session: &mut Session,
    w: &mut Generation,
    state: &Value,
    point: &str,
    mut post: Value,
) -> Value {
    let root = &w.root;
    let listener = tokio::net::UnixListener::bind(root.join("private/kill.sock")).unwrap();
    let pid = w.child.id().unwrap();
    post["turn"] = json!("ambiguous");
    session.begin(post.clone()).await;
    let mut gate = proxy::barrier(&listener, pid, b"before").await;
    let committed = matches!(point, "after" | "both-after" | "both-missing");
    if committed {
        gate.write_all(b"C").await.unwrap();
        gate = proxy::barrier(&listener, pid, b"after").await;
    }
    proxy::visible(root, false, committed);
    let mut old = session.http.take().unwrap();
    let first = old.control("snapshot").await;
    assert_eq!(first["active"], 1);
    assert_eq!(first["denied"], 4);
    assert_eq!(first["writes"], json!([899, 875, 900]));
    old.child.start_kill().unwrap();
    assert_eq!(
        old.child.wait().await.unwrap().signal(),
        Some(libc::SIGKILL)
    );
    let lost = timeout(LIMIT, session.reply()).await.unwrap();
    assert_eq!(lost["disconnected"], true);
    assert_eq!(lost["peer"], first["peer"]);
    assert_eq!(lost["requests"], first["requests"]);
    assert_eq!(
        tokio::net::TcpStream::connect(old.addr)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    let combined = point.starts_with("both-");
    if combined {
        // Keep the gate connected: the backend must die at the exact barrier
        // without a commit/rollback instruction or a synthetic response.
        assert!(w.child.try_wait().unwrap().is_none());
        w.child.start_kill().unwrap();
        assert_eq!(w.child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        simultaneous::intact(root, 1, 1, false);
    }
    let mut next = Front::bind(root, session.addr, old.addr.port()).await;
    assert_eq!(next.addr, old.addr);
    assert_eq!(next.control("open").await, false);
    session.http = Some(next);
    session.gap().await;
    if combined {
        // Death releases the advisory lock but does not retire the grant.
        competing::challenge(root, &w.table, "dead").await;
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
        return first;
    }
    locked(root).await;
    proxy::visible(root, false, point == "after");
    if point == "commit" {
        gate.write_all(b"C").await.unwrap();
        gate = proxy::barrier(&listener, pid, b"after").await;
    }
    let rollback = point == "rollback";
    gate.write_all(if rollback { b"B" } else { b"R" })
        .await
        .unwrap();
    let expected = if rollback {
        &state["saved"]
    } else {
        &post["expected"]
    };
    // The independent authenticated probe must reach the same worker after
    // the transaction settles, even though its original upstream socket died.
    assert_eq!(w.child.id(), Some(pid));
    assert!(w.child.try_wait().unwrap().is_none());
    simultaneous::intact(root, 1, 1, false);
    let (status, _, body) = exchange(&w.router, progress::A, state["jwt"].as_str(), "").await;
    assert_eq!(status, 200);
    assert_eq!(
        &serde_json::from_slice::<Value>(&body).unwrap()["progress"],
        expected
    );
    proxy::visible(root, false, !rollback);
    assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    let next = session.http.as_mut().unwrap();
    assert_eq!(next.control("open").await, false);
    assert_eq!(next.control("confirmed").await, true);
    session.admit().await;
    session
        .request(json!({"turn":"recover", "expected":expected}))
        .await;
    assert_eq!(session.http.as_mut().unwrap().control("drain").await, 0);
    first
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_http_combined_failure() {
    let fixture = capture_fixture();
    for phase in [
        "front-both-before",
        "front-both-after",
        "front-both-missing",
    ] {
        timeout(
            Duration::from_secs(100),
            handoff(&fixture, phase, Transport::Http),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_http_frontend_failure() {
    let fixture = capture_fixture();
    for phase in ["front-rollback", "front-commit", "front-after"] {
        timeout(
            Duration::from_secs(100),
            handoff(&fixture, phase, Transport::Http),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_http_keep_alive() {
    timeout(
        Duration::from_secs(100),
        handoff(&capture_fixture(), "drain", Transport::Http),
    )
    .await
    .unwrap();
}
