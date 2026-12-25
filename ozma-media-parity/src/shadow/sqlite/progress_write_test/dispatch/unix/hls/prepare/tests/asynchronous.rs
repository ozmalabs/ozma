// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use tokio::net::TcpStream;
mod active;
mod selection;
pub(in super::super) use selection::decode_switch;

async fn send_request(
    worker: &Generation,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
) -> TcpStream {
    let addr = worker.router.addr;
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let prefer = if method == "POST" {
        "Prefer: return=minimal, Respond-Async; wait=2\r\n"
    } else {
        ""
    };
    let req=format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n{prefer}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    socket.write_all(req.as_bytes()).await.unwrap();
    socket
}

async fn request(
    worker: &Generation,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
) -> (u16, Value) {
    let socket = send_request(worker, method, path, token, body).await;
    let mut bytes = Vec::new();
    timeout(LIMIT, socket.take(16384).read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    contained(&bytes, Some(token));
    let (headers, body) = std::str::from_utf8(&bytes)
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    assert!(!headers.contains("set-cookie") && !body.contains("prepare.mp4"));
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    };
    let has = |s: &str| headers.lines().any(|h| h.eq_ignore_ascii_case(s));
    if status == 202 || status == 200 || json.get("job_id").is_some() {
        assert!(has("cache-control: no-store"));
    }
    match (method, status) {
        ("POST", 202) => {
            let id = json["job_id"].as_str().unwrap();
            assert!(valid_id(id));
            let url = format!("{}{id}", jobs::PREFIX);
            assert_eq!(json, json!({"job_id":id,"status_url":url}));
            assert!(has(&format!("location: {url}")));
        }
        ("GET", 202) => {
            assert!(has("retry-after: 2"));
            assert_eq!(
                json,
                json!({"job_id":path.strip_prefix(jobs::PREFIX).unwrap(),"status":"pending"})
            );
        }
        (_, 429) => {
            assert!(has("retry-after: 5"));
            assert_eq!(json, json!({"detail":"HLS preparation queue is full"}));
        }
        (_, 204) => assert!(body.is_empty()),
        _ => (),
    }
    (status, json)
}

async fn submit(worker: &Generation, write: &str) -> String {
    let (status, value) = request(worker, "POST", POST, write, "{}").await;
    assert_eq!(status, 202);
    value["status_url"].as_str().unwrap().into()
}

async fn finish(worker: &Generation, url: &str, read: &str) -> (u16, Value) {
    timeout(LIMIT, async {
        loop {
            let response = request(worker, "GET", url, read, "").await;
            if response.0 != 202 {
                return response;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_async_hls_replies_are_not_replayed() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let launch = async |n| {
        Generation::with_profile(&root, n, ErrorProfile::A4)
            .await
            .unwrap()
    };
    let mut first = launch(1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let attempts = root.join(jobs::ATTEMPTS);
    fs::write(&attempts, []).unwrap();
    let listener = UnixListener::bind(root.join(RUNNING)).unwrap();
    let url = submit(&first, &write).await;
    let (_gate, id, pid) = paused(&listener).await;
    fs::write(root.join(jobs::LOSE), []).unwrap();
    assert_eq!(request(&first, "DELETE", &url, &write, "").await.0, 504);
    first.retire(true).await;
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert!(!root.join(format!("hls/.{id}.building")).exists());
    assert_eq!(fs::read(&attempts).unwrap(), b"PD");
    let mut second = launch(2).await;
    assert_eq!(request(&second, "GET", &url, &read, "").await.0, 404);
    let url = submit(&second, &write).await;
    let (mut gate, id, _) = paused(&listener).await;
    gate.write_u8(1).await.unwrap();
    assert_eq!(finish(&second, &url, &read).await.0, 504);
    second.retire(true).await;
    fs::remove_file(root.join(jobs::LOSE)).unwrap();
    let mut third = launch(3).await;
    assert_eq!(request(&third, "GET", &url, &read, "").await.0, 404);
    play(&third, &read, &id, 200).await;
    assert_eq!(fs::read(&attempts).unwrap(), b"PDP");
    let (status, accepted) =
        request(&third, "POST", POST, &write, r#"{"audio_stream_index":1}"#).await;
    assert_eq!(status, 202);
    let fresh = accepted["status_url"].as_str().unwrap().to_owned();
    assert_ne!(url, fresh);
    let (status, ready) = finish(&third, &fresh, &read).await;
    assert_eq!(status, 200);
    assert_eq!(ready["session_id"], id);
    assert_eq!(fs::read(&attempts).unwrap(), b"PDPP");
    third.retire(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asynchronous_hls_over_unix() {
    timeout(Duration::from_secs(90), exercise_jobs())
        .await
        .unwrap();
}

async fn exercise_jobs() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let foreign = first
        .auth
        .issue("fixture-user-2", &[Scope::Read, Scope::Write]);
    for denied in [&foreign, &read] {
        assert_eq!(request(&first, "POST", POST, denied, "{}").await.0, 403);
    }
    assert_eq!(request(&first, "POST", POST, &write, "[]").await.0, 422);
    let listener = UnixListener::bind(root.join(RUNNING)).unwrap();
    let url = submit(&first, &write).await;
    let (_gate, id, pid) = paused(&listener).await;
    assert_eq!(request(&first, "GET", &url, &read, "").await.0, 202);
    assert_eq!(submit(&first, &write).await, url);
    assert_eq!(
        request(&first, "POST", POST, &write, r#"{"audio_stream_index":1}"#)
            .await
            .0,
        429
    );
    for (method, token) in [
        ("GET", &foreign),
        ("DELETE", &foreign),
        ("DELETE", &read),
        ("GET", &write),
    ] {
        assert_eq!(request(&first, method, &url, token, "").await.0, 403);
    }
    assert_eq!(request(&first, "DELETE", &url, &write, "").await.0, 204);
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert!(!root.join(format!("hls/.{id}.building")).exists());
    assert_eq!(
        request(&first, "GET", &url, &read, "").await,
        (
            503,
            json!({"job_id":url.strip_prefix(jobs::PREFIX).unwrap(),"status":"failed","detail":"HLS preparation was cancelled"})
        )
    );
    let draining = submit(&first, &write).await;
    assert_ne!(url, draining);
    let (_gate, id, pid) = paused(&listener).await;
    first.retire(false).await;
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert!(!root.join(format!("hls/.{id}.building")).exists());
    let mut next = Generation::start(&root, 2).await;
    for old in [&url, &draining] {
        assert_eq!(request(&next, "GET", old, &read, "").await.0, 404);
    }
    // Lose a real TCP response. The already accepted job is still owned by
    // the generation, and an explicit resubmission must find that same job.
    let attempts = root.join(jobs::ATTEMPTS);
    fs::write(&attempts, []).unwrap();
    let accepted = UnixListener::bind(root.join(jobs::ACCEPTED)).unwrap();
    let socket = send_request(&next, "POST", POST, &write, "{}").await;
    let (mut reply, job_id, _) = paused(&accepted).await;
    let (mut gate, id, _) = paused(&listener).await;
    drop(socket);
    fs::remove_file(root.join(jobs::ACCEPTED)).unwrap();
    reply.write_u8(1).await.unwrap();
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    let lost = submit(&next, &write).await;
    assert_eq!(lost, format!("{}{job_id}", jobs::PREFIX));
    assert_eq!(fs::read(&attempts).unwrap(), b"PP");
    assert_eq!(request(&next, "GET", &lost, &read, "").await.0, 202);
    gate.write_u8(1).await.unwrap();
    let (code, value) = finish(&next, &lost, &read).await;
    assert_eq!(code, 200);
    assert_eq!(value["session_id"], id);
    assert_eq!(
        value,
        serde_json::from_slice::<Value>(&python(&root, Some(&id))).unwrap()
    );
    assert_eq!(submit(&next, &write).await, lost);
    assert_eq!(request(&next, "DELETE", &lost, &write, "").await.0, 409);
    play(&next, &read, &id, 200).await;
    let revoke = |at: Option<&str>| {
        assert_eq!(
            db.execute(
                "UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND offer_id=?",
                params![at, SCOPE, OFFER]
            )
            .unwrap(),
            1
        )
    };
    revoke(Some("2020-01-01T00:00:00+00:00"));
    assert_eq!(
        request(&next, "GET", &lost, &read, "").await,
        (
            404,
            json!({"detail":"HLS playback grant is no longer active"})
        )
    );
    assert_eq!(request(&next, "POST", POST, &write, "{}").await.0, 404);
    revoke(None);
    let close = format!("{HLS}{id}");
    assert_eq!(request(&next, "DELETE", &close, &foreign, "").await.0, 403);
    assert_eq!(request(&next, "DELETE", &close, &write, "").await.0, 204);
    assert_eq!(request(&next, "GET", &lost, &read, "").await.0, 410);
    play(&next, &read, &id, 404).await;
    let stale = submit(&next, &write).await;
    let (mut gate, id, _) = paused(&listener).await;
    revoke(Some("2020-01-01T00:00:00+00:00"));
    gate.write_u8(1).await.unwrap();
    assert_eq!(request(&next, "GET", &stale, &read, "").await.0, 404);
    // Wait for the pipeline's final grant check while it is still revoked.
    timeout(LIMIT, async {
        while root.join(format!("hls/.{id}.building")).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    revoke(None);
    assert_eq!(finish(&next, &stale, &read).await.0, 404);
    for _ in 2..jobs::RETAIN {
        let url = submit(&next, &write).await;
        let (_gate, _, _) = paused(&listener).await;
        assert_eq!(request(&next, "DELETE", &url, &write, "").await.0, 204);
    }
    assert_eq!(request(&next, "POST", POST, &write, "{}").await.0, 429);
    next.retire(false).await;
    assert!(!root.join("hls").join(id).exists());
}
