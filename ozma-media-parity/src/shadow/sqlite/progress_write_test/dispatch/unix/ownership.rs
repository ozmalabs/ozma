// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, os::unix::process::ExitStatusExt, process::Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
mod competing;
pub(super) mod confined;
mod packaged;
mod simultaneous;
pub(super) fn stop_before_register() {
    // SAFETY: stop only this disposable child, after hello. Its supervisor
    // verifies WIFSTOPPED before starting durable publication.
    unsafe {
        libc::raise(libc::SIGSTOP);
    }
    panic!("orphan unexpectedly resumed");
}

pub(super) fn control(root: &Path) -> PathBuf {
    if confined::enabled(root) {
        root.join("private/evidence")
    } else {
        root.join("private")
    }
}

pub(super) fn enabled(root: &Path) -> bool {
    root.join("private/owner").is_file()
}
pub(super) fn acquire(root: &Path) -> Option<File> {
    if !enabled(root) {
        return None;
    }
    let lock = File::open(root).unwrap();
    match lock.try_lock() {
        Ok(()) => Some(lock),
        Err(std::fs::TryLockError::WouldBlock) => std::process::exit(75),
        Err(e) => panic!("{e}"),
    }
}
pub(super) fn checkpoint(root: &Path, phase: &str) -> bool {
    let mode = fs::read_to_string(root.join("private/owner")).ok();
    let drain = mode.as_deref() == Some("drain");
    if !drain && mode.as_deref() != Some(phase) {
        return true;
    }
    let mut socket =
        std::os::unix::net::UnixStream::connect(root.join("private/kill.sock")).unwrap();
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    confined::acknowledge(&mut socket);
    socket.write_all(phase.as_bytes()).unwrap();
    if drain {
        let mut release = [0];
        socket.read_exact(&mut release).unwrap();
        if phase == "before" && release == *b"B" && root.join("private/front-fault").is_file() {
            return false;
        }
        assert_eq!(release, [if phase == "before" { b'C' } else { b'R' }]);
        return true;
    }
    let _ = socket.read(&mut [0]);
    false
}
fn python(root: &Path, phase: &str) -> Command {
    let mut cmd = Command::new("python3");
    cmd.env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .current_dir(root)
        .arg("-IB")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/unix_owner_fixture.py"))
        .arg(phase)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    cmd
}
async fn excluded(root: &Path) {
    let mut rival = Command::new("/proc/self/exe");
    rival
        .current_dir(root)
        .env_clear()
        .env("PROGRESS_GENERATION", "2")
        .args([
            "--ignored",
            "--exact",
            "shadow::sqlite::progress_write_test::dispatch::unix::worker",
        ])
        .stdout(Stdio::null())
        .kill_on_drop(true);
    assert_eq!(rival.status().await.unwrap().code(), Some(75));
    assert_eq!(
        python(root, "contend").status().await.unwrap().code(),
        Some(75)
    );
}

async fn playback_continuity(w: &Generation, state: &Value) {
    let jwt = state["jwt"].as_str();
    let lease = &state["lease"];
    let read = format!(
        "{READ}?session_id={}",
        lease["session_id"].as_str().unwrap()
    );
    assert!(send_to(&w.router, &read, jwt, "").await == (200, state["observed"].clone()));
    assert_eq!(
        send_to(&w.router, OPEN, jwt, &state["opening"].to_string())
            .await
            .0,
        409
    );
    let mut event = lease.clone();
    event["sequence"] = json!(2);
    event["position_ms"] = json!(725);
    event["event"] = json!("paused");
    for (field, value, status) in [
        ("generation", json!(99), 409),
        ("sequence", json!(1), 409),
        ("lease_token", json!("incorrect"), 403),
    ] {
        let mut stale = event.clone();
        stale[field] = value;
        assert_eq!(
            send_to(&w.router, EVENT, jwt, &stale.to_string()).await.0,
            status
        );
    }
    assert_eq!(
        send_to(&w.router, EVENT, jwt, &event.to_string()).await.0,
        200
    );
    event["event"] = json!("closed");
    assert_eq!(
        send_to(&w.router, EVENT, jwt, &event.to_string()).await.0,
        409
    );
}

async fn compatibility(w: &Generation, state: &Value) {
    let headers = format!("X-Emby-Token: {}\r\n", state["login"].as_str().unwrap());
    let (code, _, me) =
        direct::connection::tests::exchange(w, "GET", "/Users/Me", &headers, "").await;
    assert_eq!(code, 200);
    assert_eq!(me["Id"], "11111111-1111-4111-8111-111111111111");
    let mut path = state["master"].as_str().unwrap().to_owned();
    for i in 0..3 {
        let bytes = hls::prepare::transcode::tests::get(w, &path, 200).await;
        assert!(state["digests"][i] == format!("{:x}", Sha256::digest(&bytes)));
        if i < 2 {
            path = std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .find(|s| !s.is_empty() && !s.starts_with('#'))
                .unwrap()
                .to_owned();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Regular,
    Confined,
    Competing,
    Simultaneous,
    Published,
    Packaged,
}
async fn run(fixture: &Fixture, phase: &str, mode: Mode) {
    let sandbox = mode == Mode::Confined;
    let (scratch, _trace) = workspace(fixture);
    let root = scratch.0.canonicalize().unwrap();
    let update = fixture
        .cases
        .iter()
        .find(|c| c.name == "session at threshold")
        .unwrap();
    for (name, value) in [
        ("private/owner", phase),
        ("clock", &update.now),
        ("playback-clock", "202"),
        ("dispatches", ""),
    ] {
        fs::write(root.join(name), value).unwrap();
    }
    let mut first = python(&root, "first").spawn().unwrap();
    let mut line = String::new();
    BufReader::new(first.stdout.take().unwrap())
        .read_line(&mut line)
        .await
        .unwrap();
    let mut state: Value = serde_json::from_str(&line).unwrap();
    excluded(&root).await;
    first
        .stdin
        .take()
        .unwrap()
        .write_all(b"release\n")
        .await
        .unwrap();
    assert!(first.wait().await.unwrap().success());
    let protected = if sandbox {
        Some(confined::prepare(&root).await)
    } else {
        None
    };
    let mut w = Generation::with_profile(&root, 1, ErrorProfile::A4)
        .await
        .unwrap();
    excluded(&root).await;
    let evidence = protected.as_ref().map(|_| confined::evidence_files(&root));
    if mode == Mode::Competing {
        competing::challenge(&root, &w.table, "live").await;
    }
    playback_continuity(&w, &state).await;
    compatibility(&w, &state).await;
    interrupt(&mut w, phase, mode, evidence, |router| async {
        exchange(router, PATH, state["jwt"].as_str(), &update.raw)
            .await
            .0
    })
    .await;
    if let Some(files) = protected {
        files.check();
    }
    state["committed"] = json!(phase == "after");
    state["expected"] = if phase == "after" {
        update.body["progress"].clone()
    } else {
        state["seed"].clone()
    };
    finish(w, mode, state).await;
}

async fn interrupt<'a, F: std::future::Future<Output = u16>>(
    w: &'a mut Generation,
    phase: &str,
    mode: Mode,
    evidence: Option<confined::Files>,
    post: impl FnOnce(&'a Loopback) -> F,
) {
    let root = &w.root;
    let listener = tokio::net::UnixListener::bind(root.join("private/kill.sock")).unwrap();
    let kill = async {
        use tokio::io::AsyncReadExt;
        let (mut gate, _) = listener.accept().await.unwrap();
        assert_eq!(
            gate.peer_cred().unwrap().pid().unwrap() as u32,
            w.child.id().unwrap()
        );
        if mode == Mode::Confined {
            let mut receipt = [0; confined::RECEIPT.len()];
            gate.read_exact(&mut receipt).await.unwrap();
            assert_eq!(receipt, confined::RECEIPT);
        }
        let mut signal = vec![0; phase.len()];
        gate.read_exact(&mut signal).await.unwrap();
        assert_eq!(signal, phase.as_bytes());
        if let Some(files) = &evidence {
            files.check();
        }
        if mode == Mode::Packaged {
            simultaneous::intact(root, 1, 1, false);
            packaged::locked(root).await;
        } else {
            excluded(root).await;
        }
        if mode == Mode::Competing {
            competing::challenge(root, &w.table, "paused").await;
        }
        w.child.start_kill().unwrap();
        assert_eq!(w.child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
    };
    let (status, ()) = timeout(LIMIT, async { tokio::join!(post(&w.router), kill) })
        .await
        .unwrap();
    assert_eq!(status, 504);
    if mode == Mode::Competing {
        competing::challenge(root, &w.table, "dead").await;
    }
    if mode == Mode::Packaged {
        drop(acquire(root).unwrap());
        simultaneous::intact(root, 1, 1, false);
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    }
    w.host.fence_generation(&w.manifest.id, 1);
    for (_, name, _) in STORES {
        assert!(w
            .table
            .holders(&ResourceKey::new(LeaseKind::Storage, name))
            .is_empty());
    }
    reject_stale(root, &w.manifest);
    w.listener.abort();
}

async fn finish(w: Generation, mode: Mode, mut state: Value) {
    let root = w.root.clone();
    if mode == Mode::Competing {
        competing::successor(&w, &mut state).await;
    }
    if mode == Mode::Simultaneous {
        simultaneous::successors(&w, &mut state).await;
    }
    if mode == Mode::Published {
        simultaneous::death::published(&root, &mut state).await;
    }
    drop(w);
    let mut last = python(&root, "last").spawn().unwrap();
    let mut input = last.stdin.take().unwrap();
    input
        .write_all(format!("{state}\n").as_bytes())
        .await
        .unwrap();
    let mut ack = String::new();
    BufReader::new(last.stdout.take().unwrap())
        .read_line(&mut ack)
        .await
        .unwrap();
    assert_eq!(ack, "reopened\n");
    excluded(&root).await;
    input.write_all(b"release\n").await.unwrap();
    assert!(last.wait().await.unwrap().success());
    assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_cross_owner_handoff() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(Duration::from_secs(90), run(&fixture, phase, Mode::Regular))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Linux Landlock ABI 3+, procfs and close_range"]
async fn confined_signed_cross_owner_handoff() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(
            Duration::from_secs(90),
            run(&fixture, phase, Mode::Confined),
        )
        .await
        .unwrap();
    }
}
