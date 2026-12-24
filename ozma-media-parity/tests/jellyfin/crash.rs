//! Crash a distinct integration-test process, never the shared test runner.
use super::*;
use ozma_media_parity::jellyfin::mutations::{FixtureWriter, HlsFixture, NewSession, SessionEvent};
use serde_json::Value;
use std::{io, os::unix::process::ExitStatusExt, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    time::timeout,
};

fn barrier() -> ! {
    let mut out = io::stdout().lock();
    out.write_all(b"\njellyfin-commit-barrier\n").unwrap();
    out.flush().unwrap();
    // Never return to the transaction if the supervising test disappears.
    std::thread::park_timeout(Duration::from_secs(30));
    std::process::exit(2)
}

#[test]
#[ignore = "private subprocess for the commit-boundary SIGKILL matrix"]
fn writer_child() {
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    let seed: Value = serde_json::from_str(&line).unwrap();
    let field = |key: &str| seed[key].as_str().unwrap();
    if matches!(field("operation"), "hls-stop" | "hls-expire") {
        let mut fixture =
            HlsFixture::open(&env::current_dir().unwrap(), field("run"), field("viewer")).unwrap();
        fixture.before_unlink_for_test(barrier);
        if field("operation") == "hls-expire" {
            let _ = fixture.expiry_tick(seed["deadline"].as_i64().unwrap());
        } else {
            let _ = fixture.stop(field("login"), field("play"), field("item"));
        }
        panic!("missed HLS deletion barrier");
    }
    let mut writer =
        FixtureWriter::open(&env::current_dir().unwrap(), field("run"), field("viewer")).unwrap();
    writer.at_commit_for_test(seed["after"].as_bool().unwrap(), barrier);
    match field("operation") {
        "revoke" => {
            let _ = writer.revoke_login(field("login"));
        }
        "issue" => {
            let _ = writer.issue_ticket(field("login"), field("item"), "offer", "grant", 300);
        }
        "playback_info" => {
            let spec = NewSession {
                item: field("item"),
                offer: "offer",
                grant: "grant",
                device_id: "synthetic",
                device_name: "fixture",
                duration_ticks: None,
            };
            let _ = writer.playback_info(field("login"), spec, 300);
        }
        op @ ("progress" | "stop") => {
            let event = if op == "stop" {
                SessionEvent::Stop
            } else {
                SessionEvent::Progress {
                    position: Some(12345678),
                    paused: Some(true),
                }
            };
            let _ = writer.playback_event(
                field("login"),
                seed["sessions"][0].as_str().unwrap(),
                field("item"),
                event,
            );
        }
        _ => unreachable!(),
    }
    panic!("mutation returned without reaching commit barrier");
}

pub(super) fn python(root: &Path, mode: &str, input: Option<&Value>) -> Vec<u8> {
    let mut child = Command::new("python3")
        .args([
            "-IB",
            concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/jellyfin_fixture.py"),
            mode,
        ])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    if let Some(seed) = input {
        writeln!(child.stdin.take().unwrap(), "{seed}").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "Python {mode} failed");
    output.stdout
}

pub(super) async fn kill_writer(root: &Path, seed: &Value) {
    // A concurrent Cargo build may unlink the running test's original pathname.
    #[cfg(target_os = "linux")]
    let executable = "/proc/self/exe";
    #[cfg(not(target_os = "linux"))]
    let executable = env::current_exe().unwrap();
    let mut child = tokio::process::Command::new(executable)
        .args(["--ignored", "--exact", "crash::writer_child", "--nocapture"])
        .current_dir(root)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{seed}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(15), async {
        loop {
            let line = lines
                .next_line()
                .await
                .unwrap()
                .expect("writer exited before commit barrier");
            if line == "jellyfin-commit-barrier" {
                break;
            }
        }
    })
    .await
    .expect("writer did not reach commit barrier");
    child.start_kill().unwrap();
    let status = child.wait().await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert!(lines.next_line().await.unwrap().is_none());
}

#[tokio::test]
async fn sigkill_login_revocation_and_ticket_issue() {
    for mode in ["WAL", "DELETE"] {
        for operation in ["revoke", "issue", "progress", "stop", "playback_info"] {
            for after in [false, true] {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos();
                let dir = env::temp_dir().join(format!("jf-crash-{}-{stamp}", std::process::id()));
                fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
                let root = PrivateDir(dir);
                let mut seed: Value =
                    serde_json::from_slice(&python(&root.0, "crash-seed", None)).unwrap();
                let db = Connection::open(root.0.join("compat.sqlite")).unwrap();
                let actual: String = db
                    .query_row(&format!("PRAGMA journal_mode={mode}"), [], |r| r.get(0))
                    .unwrap();
                assert!(actual.eq_ignore_ascii_case(mode));
                drop(db);
                seed["operation"] = operation.into();
                seed["after"] = after.into();
                kill_writer(&root.0, &seed).await;
                // No mutation retry. The postcommit ticket secret died with the writer.
                let first = python(&root.0, "crash-readback", Some(&seed));
                assert_eq!(first.len(), 65);
                let reopened = FixtureWriter::open(
                    &root.0,
                    seed["run"].as_str().unwrap(),
                    seed["viewer"].as_str().unwrap(),
                )
                .unwrap();
                drop(reopened);
                let second = python(&root.0, "crash-readback", Some(&seed));
                assert!(
                    first == second,
                    "state changed on restart: {mode}, {operation}, after={after}"
                );
            }
        }
    }
}
