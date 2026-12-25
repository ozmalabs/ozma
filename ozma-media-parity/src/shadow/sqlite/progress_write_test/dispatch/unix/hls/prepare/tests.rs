// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use tokio::net::UnixListener;
mod asynchronous;
pub(super) use asynchronous::decode_switch;
mod crash;

pub(super) fn python(root: &Path, id: Option<&str>) -> Vec<u8> {
    let output = std::process::Command::new("python3")
        .arg("-IB")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/shadow/sqlite/progress_write_test/dispatch/unix/hls/source.py"
        ))
        .args(id)
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

async fn post_to(worker: &Generation, token: Option<&str>, body: &str, status: u16) -> Value {
    let (actual, headers, bytes) = exchange(&worker.router, POST, token, body).await;
    assert_eq!(actual, status);
    assert!(!headers.contains("set-cookie") && !headers.contains(ticket::INTERNAL));
    contained(&bytes, token);
    serde_json::from_slice(&bytes).unwrap()
}

async fn play(worker: &Generation, read: &str, id: &str, status: u16) {
    for asset in ASSETS {
        let path = format!("{HLS}{id}/{asset}");
        let (actual, headers, body) = exchange(&worker.router, &path, Some(read), "").await;
        assert_eq!(actual, status, "{asset}");
        if status == 200 {
            assert!(body == fs::read(worker.root.join("hls").join(id).join(asset)).unwrap());
            assert!(headers.contains("cache-control: private, no-store"));
            if asset.ends_with(".ts") {
                let mut decode = Command::new("/usr/bin/ffmpeg")
                    .env_clear()
                    .kill_on_drop(true)
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-xerror",
                        "-protocol_whitelist",
                        "pipe",
                        "-f",
                        "mpegts",
                        "-i",
                        "pipe:0",
                        "-map",
                        "0:v:0",
                        "-map",
                        "0:a:0",
                        "-f",
                        "null",
                        "-",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap();
                decode.stdin.take().unwrap().write_all(&body).await.unwrap();
                assert!(decode.wait().await.unwrap().success());
            }
        }
    }
}

pub(super) async fn paused(listener: &UnixListener) -> (UnixStream, String, u32) {
    let (mut gate, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
    let mut id = [0; 32];
    gate.read_exact(&mut id).await.unwrap();
    let id = String::from_utf8(id.to_vec()).unwrap();
    assert!(valid_id(&id));
    let pid = gate.read_u32().await.unwrap();
    (gate, id, pid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synchronous_hls_post_over_unix() {
    timeout(Duration::from_secs(75), exercise()).await.unwrap();
}

async fn exercise() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let count = || {
        db.query_row(
            "SELECT count(*) FROM media_hls_sessions WHERE offer_id=?",
            [OFFER],
            |r| r.get::<_, usize>(0),
        )
        .unwrap()
    };
    let absent = |id: &str| {
        assert_eq!(count(), 0);
        assert!(!root.join("hls").join(id).exists());
        assert!(!root.join("hls").join(format!(".{id}.building")).exists());
        assert_eq!(
            db.query_row("SELECT count(*) FROM fixture_hls_pins", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            0
        );
    };
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let other = first
        .auth
        .issue("fixture-user-2", &[Scope::Read, Scope::Write]);
    post_to(&first, None, "", 401).await;
    for token in [&read, &other] {
        post_to(&first, Some(token), "", 403).await;
    }
    for body in [
        "[]",
        "{",
        r#"{"audio_stream_index":true}"#,
        r#"{"path":"/tmp"}"#,
    ] {
        post_to(&first, Some(&write), body, 422).await;
    }
    let listener = UnixListener::bind(root.join(RUNNING)).unwrap();
    let addr = first.router.addr;
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    socket.write_all(format!("POST {POST} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {write}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let (_gate, id, pid) = paused(&listener).await;
    assert!(Path::new(&format!("/proc/{pid}")).exists());
    post_to(&first, Some(&write), "{}", 409).await;
    first.retire(false).await;
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    absent(&id);
    fs::remove_file(root.join(RUNNING)).unwrap();
    let mut second = Generation::start(&root, 2).await;
    let revoke = |date: Option<&str>| {
        assert_eq!(
            db.execute(
                "UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND offer_id=?",
                params![date, SCOPE, OFFER]
            )
            .unwrap(),
            1
        )
    };
    let listener = UnixListener::bind(root.join(STAGED)).unwrap();
    let check = async {
        let (mut gate, id, _) = paused(&listener).await;
        assert_eq!(count(), 0);
        play(&second, &read, &id, 404).await;
        revoke(Some("2020-01-01T00:00:00+00:00"));
        gate.write_u8(1).await.unwrap();
        id
    };
    let (_, id) = tokio::join!(post_to(&second, Some(&write), "{}", 404), check);
    absent(&id);
    revoke(None);
    let fault = root.join("private/rollback-hls");
    fs::write(&fault, []).unwrap();
    let rollback = async {
        let (mut gate, id, _) = paused(&listener).await;
        gate.write_u8(1).await.unwrap();
        id
    };
    let (_, id) = tokio::join!(post_to(&second, Some(&write), "{}", 503), rollback);
    absent(&id);
    fs::remove_file(fault).unwrap();
    let drift = async {
        let (mut gate, id, _) = paused(&listener).await;
        let epoch = root.join("hls").join(ozma_capability::leases::EPOCH_FILE);
        fs::write(&epoch, "1").unwrap();
        gate.write_u8(1).await.unwrap();
        (id, epoch)
    };
    let (_, (id, epoch)) = tokio::join!(post_to(&second, Some(&write), "{}", 503), drift);
    // A fenced worker must leave the reserved stage untouched until repair.
    assert_eq!(count(), 0);
    assert!(root.join(format!("hls/.{id}.building")).is_dir());
    fs::write(epoch, "2").unwrap();
    fs::remove_file(root.join(STAGED)).unwrap();
    let ready = post_to(&second, Some(&write), "", 201).await;
    assert!(!root.join(format!("hls/.{id}.building")).exists());
    let id = ready["session_id"].as_str().unwrap();
    assert!(valid_id(id));
    assert_eq!(
        ready,
        serde_json::from_slice::<Value>(&python(&root, Some(id))).unwrap()
    );
    assert_eq!(count(), 1);
    play(&second, &read, id, 200).await;
    play(&second, &other, id, 403).await;
    assert_eq!(
        exchange(
            &second.router,
            ready["master_url"].as_str().unwrap(),
            None,
            ""
        )
        .await
        .0,
        401
    );
    let source = root.join(SOURCE);
    let original = fs::read(&source).unwrap();
    fs::write(&source, b"mutated").unwrap();
    post_to(&second, Some(&write), "{}", 503).await;
    fs::write(source, original).unwrap();
    let inode = fs::metadata(root.join("hls").join(id)).unwrap().ino();
    assert_eq!(
        post_to(&second, Some(&write), r#"{"audio_stream_index":1}"#, 200).await,
        ready
    );
    second.retire(false).await;
    let mut third = Generation::start(&root, 3).await;
    assert_eq!(
        post_to(&third, Some(&write), r#"{"audio_stream_index":1}"#, 200).await,
        ready
    );
    assert_eq!(
        fs::metadata(root.join("hls").join(id)).unwrap().ino(),
        inode
    );
    play(&third, &read, id, 200).await;
    revoke(Some("2020-01-01T00:00:00+00:00"));
    post_to(&third, Some(&write), "", 404).await;
    play(&third, &read, id, 404).await;
    third.retire(false).await;
}
