// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Foreground packaged service owns the same directory lock as the Unix worker.
use super::*;
use std::net::{Ipv4Addr, SocketAddr};
mod http;
mod proxy;
mod supervisor;

#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Direct,
    Tcp,
    Http,
}

struct Session {
    addr: SocketAddr,
    proxy: Option<proxy::Front>,
    http: Option<http::Front>,
    client_addr: SocketAddr,
    child: tokio::process::Child,
    replies: BufReader<tokio::process::ChildStdout>,
}

impl Session {
    async fn start(root: &Path, transport: Transport) -> Self {
        let port: u16 = serde_json::from_value(client(root, "setup", &Value::Null).await).unwrap();
        assert_ne!(port, 0);
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let proxy = if transport == Transport::Tcp {
            Some(proxy::Front::start(addr).await)
        } else {
            None
        };
        let http = if transport == Transport::Http {
            Some(http::Front::start(root, addr).await)
        } else {
            None
        };
        let mut child = command(root, "scripts/packaged_owner_fixture.py")
            .arg("session")
            .args(proxy.as_ref().map(|p| p.addr.port().to_string()))
            .args(http.as_ref().map(|p| p.addr.port().to_string()))
            .env("FIXTURE_KEEP_ALIVE", if http.is_some() { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let replies = BufReader::new(child.stdout.take().unwrap());
        Self {
            addr,
            client_addr: http
                .as_ref()
                .map(|p| p.addr)
                .or_else(|| proxy.as_ref().map(|p| p.addr))
                .unwrap_or(addr),
            proxy,
            http,
            child,
            replies,
        }
    }

    async fn request(&mut self, message: Value) -> Value {
        self.begin(message).await;
        self.reply().await
    }

    async fn begin(&mut self, message: Value) {
        assert_eq!(
            tokio::net::TcpListener::bind(self.client_addr)
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::AddrInUse
        );
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn reply(&mut self) -> Value {
        let mut line = String::new();
        self.replies.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn closed(&self) {
        assert_eq!(
            tokio::net::TcpStream::connect(self.addr)
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::ConnectionRefused
        );
    }
}

fn command(root: &Path, script: &str) -> Command {
    let mut cmd = Command::new("python3");
    cmd.env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", root.join("home"))
        .current_dir(root)
        .arg("-IB")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(script))
        .kill_on_drop(true);
    cmd
}

fn service(root: &Path) -> Command {
    let mut cmd = command(root, "../scripts/ozma_media_service.py");
    cmd.args(["run", "--root"]).arg(root);
    cmd
}

async fn client(root: &Path, turn: &str, state: &Value) -> Value {
    let mut child = command(root, "scripts/packaged_owner_fixture.py")
        .arg(turn)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(state.to_string().as_bytes())
        .await
        .unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success(), "client {turn}");
    serde_json::from_slice(&output.stdout).unwrap()
}

pub(super) async fn locked(root: &Path) {
    let before = competing::data_files(root);
    let files = confined::Files::new(before.clone());
    excluded(root).await;
    let rival = service(root).output().await.unwrap();
    assert_eq!(rival.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&rival.stderr).contains("single-owner lock is held"));
    assert_eq!(competing::data_files(root), before);
    files.check();
}

async fn python_interrupt(
    root: &Path,
    phase: &str,
    child: &mut tokio::process::Child,
    session: &mut Session,
) -> String {
    let listener = tokio::net::UnixListener::bind(root.join("private/python.sock")).unwrap();
    let kill = async {
        let (gate, _) = listener.accept().await.unwrap();
        assert_eq!(
            gate.peer_cred().unwrap().pid().unwrap() as u32,
            child.id().unwrap()
        );
        let mut gate = BufReader::new(gate);
        let mut receipt = String::new();
        gate.read_line(&mut receipt).await.unwrap();
        let (point, timestamp) = receipt.trim_end().split_once(' ').unwrap();
        assert_eq!(point, phase);
        chrono::DateTime::parse_from_rfc3339(timestamp).unwrap();
        locked(root).await;
        assert_eq!(
            fs::read(root.join("private/python-attempts")).unwrap(),
            b"899\n1000\n"
        );
        child.start_kill().unwrap();
        assert_eq!(child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        timestamp.to_owned()
    };
    let (reply, timestamp) = timeout(LIMIT, async {
        tokio::join!(session.request(json!({"turn":"interrupt"})), kill)
    })
    .await
    .unwrap();
    assert_eq!(reply, "disconnected");
    drop(acquire(root).unwrap());
    session.closed().await;
    timestamp
}

async fn serve(root: &Path, turn: &str, session: &mut Session) -> Value {
    serve_checked(root, turn, session, None).await
}

async fn serve_checked(
    root: &Path,
    turn: &str,
    session: &mut Session,
    recovery: Option<(&Value, &Value)>,
) -> Value {
    session.closed().await;
    let phase = fs::read_to_string(root.join("private/owner")).unwrap();
    let drain = turn == "first" && phase == "drain";
    let instrument = turn == "first" && phase.starts_with("python-");
    let mut launch = if instrument || drain {
        command(root, "scripts/packaged_progress_barrier.py")
    } else {
        service(root)
    };
    let mut child = launch.stderr(Stdio::piped()).spawn().unwrap();
    let mut logs = BufReader::new(child.stderr.take().unwrap()).lines();
    loop {
        let line = logs
            .next_line()
            .await
            .unwrap()
            .expect("packaged service exited before readiness");
        if line.contains(&format!("Uvicorn running on http://{} ", session.addr)) {
            break;
        }
    }
    assert!(child.try_wait().unwrap().is_none());
    locked(root).await;
    let mut message = json!({"turn":turn});
    if let Some((state, expected)) = recovery {
        simultaneous::intact(root, 1, 1, true);
        let front = session.http.as_mut().unwrap();
        assert_eq!(front.control("open").await, false);
        // Confirm the new Python owner against the recovered index before
        // permitting the original client to reach it through the frontend.
        client(
            root,
            "readback",
            &json!({"jwt":state["jwt"],"expected":expected}),
        )
        .await;
        assert_eq!(front.control("confirmed").await, true);
        message["expected"] = expected.clone();
    }
    session.admit().await;
    let mut result = session.request(message).await;
    if drain {
        result["saved"] = session
            .drain_write(root, child.id().unwrap(), &result, json!({"turn":"save"}))
            .await;
    } else if turn == "first" {
        session.quiesce(&result).await;
    } else if let Some(front) = &session.proxy {
        front.drain_idle().await;
    } else if let Some(front) = &mut session.http {
        assert_eq!(front.control("drain").await, 0);
    }
    if instrument {
        let timestamp = python_interrupt(root, &phase, &mut child, session).await;
        result["attempted_at"] = json!(timestamp);
        return result;
    }
    if turn == "recover" {
        // The client has observed recovery over HTTP. Lose Python without a
        // graceful shutdown while the original paused lease is still active.
        child.start_kill().unwrap();
        assert_eq!(child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        drop(acquire(root).unwrap());
        session.closed().await;
        return result;
    }
    // SAFETY: this direct child has not been reaped, so its PID cannot be reused.
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) },
        0
    );
    let status = child.wait().await.unwrap();
    assert!(status.success() || status.signal() == Some(libc::SIGTERM));
    let mut stopped = false;
    while let Some(line) = logs.next_line().await.unwrap() {
        stopped |= line.contains("Application shutdown complete");
    }
    assert!(stopped);
    session.closed().await;
    File::open(root).unwrap().try_lock().unwrap();
    result
}

async fn media(w: &Generation, state: &Value) {
    let jwt = state["jwt"].as_str();
    for asset in stores::ASSETS {
        let path = format!("{HLS}{}/{asset}", stores::SESSION);
        let (code, _, bytes) = exchange(&w.router, &path, jwt, "").await;
        assert_eq!(code, 200);
        assert!(state["assets"][asset] == format!("{:x}", Sha256::digest(bytes)));
    }
    let headers = format!("X-Emby-Token: {}\r\n", state["login"].as_str().unwrap());
    let (code, _, me) =
        direct::connection::tests::exchange(w, "GET", "/Users/Me", &headers, "").await;
    assert_eq!(code, 200);
    assert_eq!(me["Id"], "fixture-user-1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_signed_unix_handoff() {
    timeout(
        Duration::from_secs(100),
        handoff(&capture_fixture(), "packaged", Transport::Direct),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_signed_unix_interrupted() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(
            Duration::from_secs(100),
            handoff(&fixture, phase, Transport::Direct),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_inflight_progress_recovery() {
    let fixture = capture_fixture();
    for phase in ["python-before", "python-after"] {
        timeout(
            Duration::from_secs(100),
            handoff(&fixture, phase, Transport::Direct),
        )
        .await
        .unwrap();
    }
}

async fn handoff(fixture: &Fixture, phase: &str, transport: Transport) {
    let persistent = transport != Transport::Direct;
    let update = fixture
        .cases
        .iter()
        .find(|c| c.name == "session at threshold")
        .unwrap();
    let (scratch, _trace) = workspace(fixture);
    let root = &scratch.0.canonicalize().unwrap();
    let fault = phase.strip_prefix("front-");
    let combined = fault.is_some_and(|point| point.starts_with("both-"));
    let withhold = fault == Some("both-missing");
    let phase = if let Some(point) = fault {
        fs::write(root.join("private/front-fault"), point).unwrap();
        "drain"
    } else {
        phase
    };
    fs::write(root.join("private/owner"), phase).unwrap();
    fs::write(root.join("clock"), &update.now).unwrap();
    fs::write(root.join("dispatches"), []).unwrap();
    let mut session = Session::start(root, transport).await;
    let state = serve(root, "first", &mut session).await;
    session.gap().await;
    let python_crash = phase.starts_with("python-");
    let mut expected = state["seed"].clone();
    if phase == "drain" {
        expected = state["saved"].clone();
    }
    if phase == "python-after" {
        expected = update.body["progress"].clone();
        expected["updated_at"] = state["attempted_at"].clone();
    }
    if !python_crash {
        confined::persistent_wal(&root.join("index/native.sqlite"));
    }
    let mut w = Generation::on_port(root, 1, 1, ErrorProfile::A4, session.addr.port())
        .await
        .unwrap();
    assert_eq!(w.router.addr, session.addr);
    simultaneous::intact(root, 1, 1, false);
    locked(root).await;
    session.admit().await;
    let jwt = state["jwt"].as_str();
    if !persistent {
        let (status, _, body) = exchange(&w.router, progress::A, jwt, "").await;
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["progress"],
            expected
        );
    }
    session
        .request(json!({"turn":"worker", "expected": expected}))
        .await;
    if !persistent {
        playback_continuity(&w, &state).await;
        media(&w, &state).await;
    }
    session.request(json!({"turn":"paused"})).await;
    let post = json!({"turn":"progress", "raw":update.raw, "expected": update.body["progress"]});
    let mut first_front = None;
    if let Some(point) = fault {
        first_front = Some(http::interrupt_front(&mut session, &mut w, &state, point, post).await);
        if combined {
            let lock = File::open(root).unwrap();
            lock.try_lock().unwrap();
            if withhold {
                fs::rename(
                    control(root).join("storage-leases.json"),
                    control(root).join("withheld"),
                )
                .unwrap();
            }
            w.host.fence_generation(&w.manifest.id, 1);
            w.listener.abort();
            reject_stale(root, &w.manifest);
        } else {
            w.retire(false).await;
        }
    } else if python_crash {
        // Read back the uncertain Python write; never submit it to Rust.
        w.retire(false).await;
    } else if matches!(phase, "packaged" | "drain") {
        let response = if phase == "drain" {
            session
                .drain_write(root, w.child.id().unwrap(), &state, post)
                .await
        } else {
            session.request(post).await
        };
        assert_eq!(response["status"], 200);
        assert_eq!(response["body"], update.body);
        if phase != "drain" {
            session.quiesce(&state).await;
        }
        w.retire(false).await;
    } else {
        interrupt(&mut w, phase, Mode::Packaged, None, |_| async {
            serde_json::from_value(session.request(post).await["status"].clone()).unwrap()
        })
        .await;
    }
    // The fault selector only injects the loss. Decide takeover from the
    // actual provider state and disk evidence after fencing.
    let missing = combined && !control(root).join("storage-leases.json").is_file();
    if combined {
        for (_, name, _) in STORES {
            assert_eq!(
                w.table
                    .holders(&ResourceKey::new(LeaseKind::Storage, name))
                    .len(),
                usize::from(missing)
            );
        }
        assert_eq!(missing, withhold);
    }
    if missing {
        assert!(!control(root).join("storage-leases.json").exists());
        competing::refused(root, "missing", 2).await;
    } else {
        simultaneous::intact(root, 1, 1, true);
    }
    assert_eq!(exchange(&w.router, progress::A, jwt, "").await.0, 503);
    w.router.close().await;
    assert_eq!(
        w.router
            .progress_posts
            .load(std::sync::atomic::Ordering::SeqCst),
        usize::from(!python_crash)
    );
    session.closed().await;
    drop(w);
    if combined {
        let front = session.http.as_mut().unwrap();
        assert_eq!(front.control("open").await, false);
        if missing {
            assert_eq!(front.control("seal").await, true);
            assert_eq!(front.control("open").await, false);
        }
    }
    session.gap().await;
    if matches!(phase, "before" | "after") {
        serve(root, "recover", &mut session).await;
        simultaneous::intact(root, 1, 1, true);
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    }
    let summary = if missing {
        session.closed().await;
        session.request(json!({"turn":"summary"})).await
    } else if combined {
        simultaneous::intact(root, 1, 1, true);
        let expected = if fault == Some("both-before") {
            &state["saved"]
        } else {
            &update.body["progress"]
        };
        serve_checked(root, "last", &mut session, Some((&state, expected))).await
    } else {
        serve(root, "last", &mut session).await
    };
    assert!(session.child.wait().await.unwrap().success());
    if let Some(front) = session.proxy.take() {
        front.finish(summary, phase == "drain").await;
    } else if let Some(front) = session.http.take() {
        if let Some(first) = first_front {
            let owners = if missing {
                2
            } else if combined {
                3
            } else {
                4
            };
            front.finish_reconnect(summary, first, owners).await;
        } else {
            front.finish(summary).await;
        }
    }
    client(root, "audit", &state).await;
    if phase == "drain" {
        assert_eq!(
            fs::read(root.join("private/python-attempts")).unwrap(),
            b"899\n875\n"
        );
    }
    if python_crash {
        assert!(fs::read(root.join("dispatches")).unwrap().is_empty());
        assert_eq!(
            fs::read(root.join("private/python-attempts")).unwrap(),
            b"899\n1000\n"
        );
    } else {
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    }
}
