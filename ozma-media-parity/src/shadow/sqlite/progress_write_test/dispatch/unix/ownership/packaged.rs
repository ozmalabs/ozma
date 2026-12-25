// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Foreground packaged service owns the same directory lock as the Unix worker.
use super::*;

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

async fn serve(root: &Path, turn: &str, state: &Value) -> Value {
    let mut child = service(root).stderr(Stdio::piped()).spawn().unwrap();
    let mut logs = BufReader::new(child.stderr.take().unwrap()).lines();
    loop {
        let line = logs
            .next_line()
            .await
            .unwrap()
            .expect("packaged service exited before readiness");
        if line.contains("Uvicorn running on http://127.0.0.1:") {
            break;
        }
    }
    assert!(child.try_wait().unwrap().is_none());
    locked(root).await;
    let result = client(root, turn, state).await;
    if turn == "recover" {
        // The client has observed recovery over HTTP. Lose Python without a
        // graceful shutdown while the original paused lease is still active.
        child.start_kill().unwrap();
        assert_eq!(child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        drop(acquire(root).unwrap());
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
        handoff(&capture_fixture(), "packaged"),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_signed_unix_interrupted() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(Duration::from_secs(100), handoff(&fixture, phase))
            .await
            .unwrap();
    }
}

async fn handoff(fixture: &Fixture, phase: &str) {
    let update = fixture
        .cases
        .iter()
        .find(|c| c.name == "session at threshold")
        .unwrap();
    let (scratch, _trace) = workspace(fixture);
    let root = &scratch.0.canonicalize().unwrap();
    fs::write(root.join("private/owner"), phase).unwrap();
    fs::write(root.join("clock"), &update.now).unwrap();
    fs::write(root.join("dispatches"), []).unwrap();
    client(root, "setup", &Value::Null).await;
    let mut state = serve(root, "first", &Value::Null).await;
    confined::persistent_wal(&root.join("index/native.sqlite"));
    let mut w = Generation::with_profile(root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    simultaneous::intact(root, 1, 1, false);
    locked(root).await;
    let jwt = state["jwt"].as_str();
    let (status, _, body) = exchange(&w.router, progress::A, jwt, "").await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["progress"],
        state["seed"]
    );
    playback_continuity(&w, &state).await;
    media(&w, &state).await;
    if phase == "packaged" {
        assert_eq!(
            send_to(&w.router, PATH, jwt, &update.raw).await,
            (200, update.body.clone())
        );
        w.retire(false).await;
    } else {
        interrupt(&mut w, phase, Mode::Packaged, None, &state, &update.raw).await;
    }
    simultaneous::intact(root, 1, 1, true);
    assert_eq!(exchange(&w.router, progress::A, jwt, "").await.0, 503);
    drop(w);
    state["expected"] = if phase == "before" {
        state["seed"].clone()
    } else {
        update.body["progress"].clone()
    };
    if phase != "packaged" {
        serve(root, "recover", &state).await;
        simultaneous::intact(root, 1, 1, true);
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    }
    serve(root, "last", &state).await;
    client(root, "audit", &state).await;
    assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
}
