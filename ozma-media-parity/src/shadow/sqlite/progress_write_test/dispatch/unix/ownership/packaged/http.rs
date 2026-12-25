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
        let mut child = command(root, "scripts/packaged_http_front.py")
            .arg(backend.port().to_string())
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_http_keep_alive() {
    timeout(
        Duration::from_secs(100),
        handoff(&capture_fixture(), "drain", Transport::Http),
    )
    .await
    .unwrap();
}
