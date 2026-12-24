// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Terminal binary tests against the local fake controller, synthetic clip,
//! synthetic HLS, and real headless mpv.

mod common;

use common::{
    directory_contains, first_non_default_mpv_audio_device, generate_clip, generate_hls,
    process_cmdlines_containing, token_file, FakeController, TempDir, TOKEN, WORK_ID,
};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct CliProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<(bool, String)>,
    reader_threads: Vec<JoinHandle<()>>,
    lines: Vec<(bool, String)>,
    cursor: usize,
}

impl CliProcess {
    fn spawn(args: &[String]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
            .args(args)
            .env_remove("OZMA_MEDIA_TOKEN")
            .env_remove("OZMA_MEDIA_TOKEN_FILE")
            .env_remove("OZMA_MEDIA_URL")
            .env_remove("OZMA_MEDIA_STATE_DIR")
            .env_remove("OZMA_MEDIA_DESTINATION")
            .env_remove("OZMA_MEDIA_HEADLESS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ozma-media-native");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let stdout_thread = {
            let tx = tx.clone();
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let _ = tx.send((true, line));
                }
            })
        };
        let stderr_thread = thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send((false, line));
            }
        });
        Self {
            child,
            stdin,
            rx,
            reader_threads: vec![stdout_thread, stderr_thread],
            lines: Vec::new(),
            cursor: 0,
        }
    }

    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").expect("write cli command");
        stdin.flush().expect("flush cli command");
    }

    fn wait_for(&mut self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            while self.cursor < self.lines.len() {
                let (is_out, line) = &self.lines[self.cursor];
                self.cursor += 1;
                if *is_out && line.contains(needle) {
                    return line.clone();
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "timed out waiting for {needle:?}; captured lines:\n{}",
                    self.all_text()
                );
            }
            match self.rx.recv_timeout(remaining) {
                Ok(item) => self.lines.push(item),
                Err(RecvTimeoutError::Timeout) => {
                    panic!(
                        "timed out waiting for {needle:?}; captured lines:\n{}",
                        self.all_text()
                    );
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!(
                        "output closed before {needle:?}; captured lines:\n{}",
                        self.all_text()
                    );
                }
            }
        }
    }

    fn drain_available(&mut self) {
        while let Ok(item) = self.rx.try_recv() {
            self.lines.push(item);
        }
    }

    fn all_text(&self) -> String {
        self.lines
            .iter()
            .map(|(out, line)| format!("{} {line}", if *out { "OUT" } else { "ERR" }))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn finish(mut self) -> (std::process::ExitStatus, String) {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            match self.child.try_wait().expect("try_wait") {
                Some(status) => break status,
                None => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        break self.child.wait().expect("wait after kill");
                    }
                    thread::sleep(Duration::from_millis(30));
                }
            }
        };
        for handle in self.reader_threads.drain(..) {
            let _ = handle.join();
        }
        self.drain_available();
        let text = self.all_text();
        (status, text)
    }
}

impl Drop for CliProcess {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Fixture {
    _media_dir: TempDir,
    state_dir: TempDir,
    token_dir: TempDir,
    token_path: std::path::PathBuf,
    fake: FakeController,
}

fn fixture() -> Fixture {
    let media_dir = TempDir::new("ozma-media-native-cli-media");
    let clip = generate_clip(&media_dir.path);
    let hls = generate_hls(&media_dir.path, &clip);
    let fake = FakeController::start(&clip, &hls);
    let state_dir = TempDir::new("ozma-media-native-cli-state");
    let token_dir = TempDir::new("ozma-media-native-cli-token");
    let token_path = token_file(&token_dir.path, TOKEN);
    Fixture {
        _media_dir: media_dir,
        state_dir,
        token_dir,
        token_path,
        fake,
    }
}

fn cli_args(f: &Fixture, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--base-url".into(),
        f.fake.base_url(),
        "--token-file".into(),
        f.token_path.to_string_lossy().into_owned(),
        "--state-dir".into(),
        f.state_dir.path.to_string_lossy().into_owned(),
        "--mpv".into(),
        "mpv".into(),
        "--headless".into(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    args
}

fn parse_position(line: &str) -> u64 {
    // Matches "position_ms: 1234" and "position_ms=1234".
    let marker = "position_ms";
    let start = line.find(marker).expect("position marker");
    let tail = &line[start + marker.len()..];
    let digits: String = tail
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().expect("position number")
}

#[test]
fn terminal_repl_browse_search_select_tracks_play_pause_seek_resume_stop_direct_and_hls() {
    let f = fixture();
    let args = cli_args(&f, &["repl"]);
    let mut cli = CliProcess::spawn(&args);

    cli.send("search Synth");
    let search_line = cli.wait_for("Synthetic Clip", Duration::from_secs(5));
    assert!(search_line.contains(WORK_ID), "{search_line}");
    assert!(search_line.contains("edition=ozma-local:clip1"));

    cli.send("browse");
    let browse_line = cli.wait_for("Synthetic Clip", Duration::from_secs(5));
    assert!(browse_line.contains(WORK_ID));

    cli.send("select movie:tmdb:123");
    cli.wait_for("offer_id: offer:synthetic-clip", Duration::from_secs(5));
    cli.wait_for("work_id: movie:tmdb:123", Duration::from_secs(5));

    cli.send("tracks offer:synthetic-clip");
    cli.wait_for("audio[0]", Duration::from_secs(5));
    cli.wait_for("subtitle[0]", Duration::from_secs(5));

    cli.send("play movie:tmdb:123 --resume");
    cli.wait_for("state: playing", Duration::from_secs(15));
    let direct_lease = f.fake.active_lease().expect("direct active lease");
    assert_eq!(direct_lease.encoder_id, "direct");
    assert_eq!(direct_lease.destination_id, "local");
    assert!(direct_lease.owner_id.starts_with("native-"));
    assert!(f
        .fake
        .requests()
        .iter()
        .any(|r| r.path.contains("/api/v1/media/playback/open")));
    assert!(process_cmdlines_containing(TOKEN).is_empty());
    assert!(process_cmdlines_containing(&direct_lease.lease_token).is_empty());
    assert!(!directory_contains(&f.state_dir.path, TOKEN));
    assert!(!directory_contains(&f.state_dir.path, &direct_lease.lease_token));

    cli.send("pause");
    cli.wait_for("state: paused", Duration::from_secs(5));
    assert_eq!(
        f.fake
            .lease(&direct_lease.session_id)
            .unwrap()
            .events
            .last()
            .unwrap()
            .0,
        "paused"
    );

    cli.send("seek 2");
    let seek_line = cli.wait_for("seeked position_ms:", Duration::from_secs(5));
    let position = parse_position(&seek_line);
    assert!((1000..=4000).contains(&position), "seek line: {seek_line}");
    assert_eq!(
        f.fake
            .lease(&direct_lease.session_id)
            .unwrap()
            .events
            .last()
            .unwrap()
            .0,
        "seeked"
    );

    cli.send("resume");
    let resumed = cli.wait_for("state: playing", Duration::from_secs(5));
    assert!(resumed.contains("position_ms"), "{resumed}");

    cli.send("status");
    cli.wait_for("lease: active", Duration::from_secs(5));
    cli.wait_for("intent: playing (2)", Duration::from_secs(5));

    cli.send("stop");
    let stopped = cli.wait_for("stopped position_ms:", Duration::from_secs(6));
    assert!(stopped.contains("state: closed"), "{stopped}");
    assert!(stopped.contains("lease: closed"), "{stopped}");
    let direct_closed = f.fake.lease(&direct_lease.session_id).unwrap();
    assert_eq!(direct_closed.state, "closed");
    assert_eq!(direct_closed.events.last().unwrap().0, "closed");
    assert!(f.fake.active_lease().is_none());

    // HLS session with track selection and a real mpv audio-device destination.
    let audio_device = first_non_default_mpv_audio_device();
    cli.send(&format!(
        "play movie:tmdb:123 --hls --audio 2 --subtitle 3 --no-resume --destination {audio_device}"
    ));
    let hls_line = cli.wait_for("hls_session_id:", Duration::from_secs(15));
    let hls_id = hls_line
        .split_once("hls_session_id:")
        .unwrap()
        .1
        .trim()
        .to_string();
    assert_eq!(hls_id.len(), 32);
    cli.wait_for("state: playing", Duration::from_secs(15));
    let transport_line = cli.wait_for("audio_device=", Duration::from_secs(5));
    assert!(transport_line.contains(&format!("audio_device={audio_device}")), "{transport_line}");
    let hls_lease = f.fake.active_lease().expect("HLS active lease");
    assert_eq!(hls_lease.encoder_id, hls_id);
    assert_eq!(hls_lease.destination_id, audio_device);
    let hls_session = f
        .fake
        .hls_sessions()
        .into_iter()
        .find(|s| s.session_id == hls_id && !s.closed)
        .expect("active HLS session");
    assert_eq!(hls_session.body["audio_stream_index"], 2);
    assert_eq!(hls_session.body["subtitle_stream_index"], 3);
    assert!(process_cmdlines_containing(&hls_lease.lease_token).is_empty());

    // The same terminal player reuses its intent reducer; the binding
    // generation is strictly greater than the first session's generation 1.
    cli.send("status");
    cli.wait_for("intent: playing (2) generation=2", Duration::from_secs(5));

    cli.send("wait 500");
    cli.wait_for("lease: active", Duration::from_secs(5));
    cli.send("stop");
    let hls_stopped = cli.wait_for("stopped position_ms:", Duration::from_secs(8));
    assert!(hls_stopped.contains("state: closed"), "{hls_stopped}");
    assert!(f.fake.hls_deleted().contains(&hls_id));
    assert!(f.fake.active_lease().is_none());

    // A second stop reports closed without restarting playback.
    cli.send("stop");
    cli.wait_for("stopped position_ms:", Duration::from_secs(5));

    // An unknown non-default destination is rejected before opening a lease.
    cli.send("play movie:tmdb:123 --no-resume --destination not-a-real-mpv-device");
    let refused = cli.wait_for("destination error:", Duration::from_secs(6));
    assert!(refused.contains("not an available mpv audio device"), "{refused}");
    assert!(f.fake.active_lease().is_none());

    cli.send("quit");
    let (status, output) = cli.finish();
    assert!(status.success(), "cli exited {status}: {output}");
    assert!(!output.contains(TOKEN), "controller token leaked: {output}");
    assert!(!output.contains(&direct_lease.lease_token), "direct lease token leaked");
    assert!(!output.contains(&hls_lease.lease_token), "hls lease token leaked");
    assert!(!output.contains("lease_token="), "lease token field printed");
    assert!(!directory_contains(&f.state_dir.path, TOKEN));
    assert!(!directory_contains(&f.state_dir.path, &direct_lease.lease_token));
    assert!(!directory_contains(&f.state_dir.path, &hls_lease.lease_token));
}

#[test]
fn terminal_one_shot_commands_and_auth_failures_preserve_credentials() {
    let f = fixture();
    let args = cli_args(&f, &["--json", "browse"]);
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .args(&args)
        .env_remove("OZMA_MEDIA_TOKEN")
        .env_remove("OZMA_MEDIA_TOKEN_FILE")
        .output()
        .expect("run one-shot browse");
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Synthetic Clip"));
    assert!(stdout.contains(WORK_ID));
    assert!(!stdout.contains(TOKEN));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));

    // Wrong credential: HTTP 401, exit 1, credential not echoed.
    let wrong_token = "wrong-secret-token-should-not-print";
    let wrong_path = token_file(&f.token_dir.path, wrong_token);
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .args([
            "--base-url",
            &f.fake.base_url(),
            "--token-file",
            wrong_path.to_str().unwrap(),
            "--state-dir",
            f.state_dir.path.to_str().unwrap(),
            "browse",
        ])
        .env_remove("OZMA_MEDIA_TOKEN")
        .env_remove("OZMA_MEDIA_TOKEN_FILE")
        .output()
        .expect("run wrong-token browse");
    assert_eq!(output.status.code(), Some(1));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("401"), "{combined}");
    assert!(!combined.contains(wrong_token), "{combined}");
    assert!(!combined.contains(TOKEN), "{combined}");

    // Missing credential: exit 2 with a credential guidance message.
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .args([
            "--base-url",
            &f.fake.base_url(),
            "--state-dir",
            f.state_dir.path.to_str().unwrap(),
            "browse",
        ])
        .env_remove("OZMA_MEDIA_TOKEN")
        .env_remove("OZMA_MEDIA_TOKEN_FILE")
        .output()
        .expect("run missing-token browse");
    assert_eq!(output.status.code(), Some(2));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("credential required"), "{combined}");
    assert!(!combined.contains(TOKEN));

    // Plaintext HTTP to a non-loopback controller is refused before any request.
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .args([
            "--base-url",
            "http://192.168.1.10:7382",
            "--token-file",
            f.token_path.to_str().unwrap(),
            "--state-dir",
            f.state_dir.path.to_str().unwrap(),
            "browse",
        ])
        .env_remove("OZMA_MEDIA_TOKEN")
        .env_remove("OZMA_MEDIA_TOKEN_FILE")
        .output()
        .expect("run non-loopback http browse");
    assert_eq!(output.status.code(), Some(2));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("plaintext http is only allowed for loopback"),
        "{combined}"
    );
    assert!(!combined.contains(TOKEN));

    // Credential from stdin is accepted without ever entering argv.
    let child = Command::new(env!("CARGO_BIN_EXE_ozma-media-native"))
        .args([
            "--base-url",
            &f.fake.base_url(),
            "--token-stdin",
            "--state-dir",
            f.state_dir.path.to_str().unwrap(),
            "search",
            "Synth",
        ])
        .env_remove("OZMA_MEDIA_TOKEN")
        .env_remove("OZMA_MEDIA_TOKEN_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn token-stdin search");
    let mut child = child;
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{TOKEN}").unwrap();
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Synthetic Clip"), "{stdout}");
    assert!(!stdout.contains(TOKEN));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(TOKEN));
}
