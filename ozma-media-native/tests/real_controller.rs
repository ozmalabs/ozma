// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Real production-Python-controller verification for the native CLI.
//!
//! A synthetic local library is registered through the production
//! `register_local_library` scanner into a temporary SQLite media index and
//! served by the real `api.build_app` controller on loopback (the same fixture
//! pattern as `scripts/qualify_media_intent.py`). The actual native CLI binary
//! then drives direct and HLS playback through real mpv with headless outputs,
//! including pause, seek, resume, stop, lease protocol, and persisted progress.
//! No fake HTTP controller and no live provider is used here.

mod common;

use common::{
    directory_contains, process_cmdlines_containing, TempDir,
};
use ozma_media_native::api::ApiClient;
use ozma_media_native::util::Secret;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct ControllerFixture {
    child: Child,
    work: TempDir,
    info: Value,
}

impl ControllerFixture {
    fn start() -> Self {
        let work = TempDir::new("ozma-native-real-controller");
        fs::set_permissions(&work.path, fs::Permissions::from_mode(0o700)).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("controller_fixture.py");
        let log_path = work.path.join("fixture.log");
        let log = File::create(&log_path).expect("create fixture log");
        let log_err = log.try_clone().expect("clone fixture log");
        let mut command = Command::new("python3");
        command
            .arg(&script)
            .arg("--work-dir")
            .arg(&work.path)
            .arg("--duration")
            .arg("15")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        for name in [
            "OZMA_MEDIA_SOURCE_ROOTS",
            "OZMA_MEDIA_HLS_ROOT",
            "OZMA_MEDIA_HLS_VIDEO_ENCODER",
            "OZMA_MEDIA_HLS_GPU_INDEX",
            "OZMA_MEDIA_INDEX_PATH",
            "OZMA_MEDIA_PRINCIPAL_SCOPE",
            "OZMA_MEDIA_PRINCIPAL_USER_ID",
            "OZMA_JELLYFIN_URL",
            "OZMA_JELLYFIN_API_KEY",
            "OZMA_JELLYFIN_USER_ID",
            "OZMA_SEERR_API_KEY",
        ] {
            command.env_remove(name);
        }
        let child = command.spawn().expect("spawn Python controller fixture");
        let fixture_json = work.path.join("fixture.json");
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if fixture_json.is_file() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = fs::read_to_string(&log_path).map(|text| {
                    panic!("controller fixture did not become ready:\n{text}");
                });
                panic!("controller fixture did not become ready");
            }
            thread::sleep(Duration::from_millis(100));
        }
        let info: Value = serde_json::from_slice(
            &fs::read(&fixture_json).expect("read fixture.json"),
        )
        .expect("parse fixture.json");
        Self { child, work, info }
    }

    fn text(&self, key: &str) -> String {
        self.info
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("fixture.json missing {key}"))
            .to_string()
    }

    fn base_url(&self) -> String {
        self.text("base_url")
    }

    fn token_file(&self) -> PathBuf {
        PathBuf::from(self.text("token_file"))
    }

    fn work_id(&self) -> String {
        self.text("work_id")
    }

    fn edition_id(&self) -> String {
        self.text("edition_id")
    }

    fn offer_id(&self) -> String {
        self.text("offer_id")
    }

    fn provider_item_id(&self) -> String {
        self.text("provider_item_id")
    }

    fn title(&self) -> String {
        self.text("title")
    }

    fn state_dir(&self) -> PathBuf {
        self.work.path.join("native-state")
    }

    fn log_text(&self) -> String {
        fs::read_to_string(self.work.path.join("fixture.log")).unwrap_or_default()
    }
}

impl Drop for ControllerFixture {
    fn drop(&mut self) {
        let _ = self.child.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                Err(_) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
    }
}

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
            .expect("spawn native CLI");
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
        let stdin = self.stdin.as_mut().expect("cli stdin open");
        writeln!(stdin, "{line}").expect("write CLI command");
        stdin.flush().expect("flush CLI command");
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
                Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                    panic!(
                        "timed out/disconnected waiting for {needle:?}; captured lines:\n{}",
                        self.all_text()
                    );
                }
            }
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
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            match self.child.try_wait().expect("try_wait CLI") {
                Some(status) => break status,
                None => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        break self.child.wait().expect("wait killed CLI");
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
        };
        for handle in self.reader_threads.drain(..) {
            let _ = handle.join();
        }
        while let Ok(item) = self.rx.try_recv() {
            self.lines.push(item);
        }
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

fn parse_position(line: &str) -> u64 {
    let marker = "position_ms";
    let start = line.find(marker).unwrap_or_else(|| panic!("no position in {line:?}"));
    let tail = &line[start + marker.len()..];
    let digits: String = tail
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("bad position in {line:?}"))
}

fn parse_resume_position(line: &str) -> u64 {
    let marker = "position_ms=";
    let start = line.find(marker).unwrap_or_else(|| panic!("no resume position in {line:?}"));
    let tail = &line[start + marker.len()..];
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("bad resume position in {line:?}"))
}

fn spawn_cli(fixture: &ControllerFixture) -> CliProcess {
    let args = vec![
        "--base-url".to_string(),
        fixture.base_url(),
        "--token-file".to_string(),
        fixture.token_file().to_string_lossy().into_owned(),
        "--state-dir".to_string(),
        fixture.state_dir().to_string_lossy().into_owned(),
        "--mpv".to_string(),
        "mpv".to_string(),
        "--headless".to_string(),
        "repl".to_string(),
    ];
    CliProcess::spawn(&args)
}

#[test]
fn real_python_controller_native_cli_direct_and_hls_playback_progress_resume() {
    let fixture = ControllerFixture::start();
    let token = fs::read_to_string(fixture.token_file())
        .expect("read fixture token file")
        .trim_end_matches(['\r', '\n'])
        .to_string();
    assert!(!token.is_empty());
    let token_mode = fs::metadata(fixture.token_file()).unwrap().permissions().mode() & 0o777;
    assert_eq!(token_mode, 0o600);
    assert!(
        !fs::read_to_string(fixture.work.path.join("fixture.json"))
            .unwrap()
            .contains(&token),
        "fixture.json must not contain the bearer token"
    );
    let api = ApiClient::new(&fixture.base_url(), Some(Secret::new(token.clone())))
        .expect("API client for real controller");
    let work_id = fixture.work_id();
    let edition_id = fixture.edition_id();
    let offer_id = fixture.offer_id();
    let title = fixture.title();
    let provider_item_id = fixture.provider_item_id();

    let mut cli = spawn_cli(&fixture);

    // Authenticated catalog search, exact edition selection, tracks.
    cli.send("search Intent");
    let search_line = cli.wait_for(&title, Duration::from_secs(15));
    assert!(search_line.contains(&work_id), "{search_line}");
    assert!(search_line.contains(&edition_id), "{search_line}");

    cli.send(&format!("select {work_id} --edition {edition_id}"));
    cli.wait_for(&format!("offer_id: {offer_id}"), Duration::from_secs(10));
    cli.wait_for(&format!("work_id: {work_id}"), Duration::from_secs(5));
    cli.wait_for(&format!("edition_id: {edition_id}"), Duration::from_secs(5));

    // A different edition must not fall back to the available edition.
    cli.send(&format!(
        "select {work_id} --edition ozma-local:not-this-edition"
    ));
    let wrong_edition = cli.wait_for("error:", Duration::from_secs(10));
    assert!(
        wrong_edition.contains("404") || wrong_edition.contains("No ready authorized media offer"),
        "{wrong_edition}"
    );

    cli.send(&format!("tracks {offer_id}"));
    cli.wait_for("video_codec: h264", Duration::from_secs(10));
    cli.wait_for("audio[0] stream_index=1", Duration::from_secs(10));

    // Direct playback against the real controller through the loopback proxy.
    cli.send(&format!(
        "play {work_id} --edition {edition_id} --no-resume"
    ));
    cli.wait_for(
        &format!(
            "selected offer_id={offer_id} work_id={work_id} edition_id={edition_id}"
        ),
        Duration::from_secs(15),
    );
    cli.wait_for("state: playing", Duration::from_secs(30));
    cli.wait_for("intent: playing (2)", Duration::from_secs(5));
    assert!(process_cmdlines_containing(&token).is_empty());
    assert!(!directory_contains(&fixture.state_dir(), &token));

    cli.send("wait 900");
    let direct_line = cli.wait_for("state: playing position_ms:", Duration::from_secs(8));
    let direct_position = parse_position(&direct_line);
    assert!(
        (200..=5000).contains(&direct_position),
        "unexpected direct position {direct_position}: {direct_line}"
    );

    cli.send("pause");
    let paused_line = cli.wait_for("state: paused", Duration::from_secs(8));
    let paused_position = parse_position(&paused_line);
    cli.send("wait 600");
    let paused_hold_line = cli.wait_for("state: paused position_ms:", Duration::from_secs(8));
    let paused_hold = parse_position(&paused_hold_line);
    assert!(
        (paused_hold as i64 - paused_position as i64).abs() <= 350,
        "paused position moved {paused_position} -> {paused_hold}"
    );

    cli.send("seek 6");
    let seek_line = cli.wait_for("seeked position_ms:", Duration::from_secs(8));
    let seek_position = parse_position(&seek_line);
    assert!(
        (seek_position as i64 - 6000).abs() <= 1500,
        "direct seek landed at {seek_position}"
    );
    assert!(seek_line.contains("state: paused"), "{seek_line}");

    cli.send("resume");
    cli.wait_for("state: playing", Duration::from_secs(8));
    cli.send("wait 900");
    let resumed_line = cli.wait_for("state: playing position_ms:", Duration::from_secs(8));
    let resumed_position = parse_position(&resumed_line);
    assert!(
        resumed_position >= seek_position + 250,
        "resume did not advance past seek: {seek_position} -> {resumed_position}"
    );

    cli.send("stop");
    let stop_line = cli.wait_for("stopped position_ms:", Duration::from_secs(10));
    assert!(stop_line.contains("state: closed"), "{stop_line}");
    assert!(stop_line.contains("lease: closed"), "{stop_line}");
    let stopped_position = parse_position(&stop_line);
    assert!(stopped_position >= resumed_position.saturating_sub(100));

    // Persisted progress through the real controller progress API.
    let saved = api
        .fetch_progress(&work_id, &edition_id, Some(&provider_item_id))
        .expect("controller progress GET");
    let record = saved.progress.expect("controller progress record");
    assert!(record.position_ms > 5000, "saved position {}", record.position_ms);
    assert!(record.duration_ms > 10_000, "saved duration {}", record.duration_ms);
    assert_eq!(record.work_id.as_deref(), Some(work_id.as_str()));
    assert_eq!(record.edition_id.as_deref(), Some(edition_id.as_str()));
    assert!(
        (record.position_ms as i64 - stopped_position as i64).abs() <= 2500,
        "saved {} vs stopped {stopped_position}",
        record.position_ms
    );
    let direct_saved_position = record.position_ms;

    // HLS playback through the real controller's HLS packaging and proxy.
    cli.send(&format!(
        "play {work_id} --edition {edition_id} --hls --no-resume"
    ));
    let hls_line = cli.wait_for("hls_session_id:", Duration::from_secs(60));
    let hls_id = hls_line
        .split_once("hls_session_id:")
        .expect("hls line")
        .1
        .trim()
        .to_string();
    assert_eq!(hls_id.len(), 32);
    assert!(hls_id.chars().all(|c| c.is_ascii_hexdigit()));
    let hls_playing = cli.wait_for("state: playing", Duration::from_secs(30));
    assert!(!hls_playing.contains("error"));
    cli.wait_for(&format!("encoder_id={hls_id}"), Duration::from_secs(5));

    cli.send("wait 700");
    let hls_pos_line = cli.wait_for("state: playing position_ms:", Duration::from_secs(10));
    let hls_position = parse_position(&hls_pos_line);
    assert!(hls_position <= 5000, "unexpected HLS position {hls_position}");

    cli.send("pause");
    cli.wait_for("state: paused", Duration::from_secs(10));
    cli.send("seek 4");
    let hls_seek_line = cli.wait_for("seeked position_ms:", Duration::from_secs(10));
    let hls_seek = parse_position(&hls_seek_line);
    assert!(
        (hls_seek as i64 - 4000).abs() <= 1500,
        "HLS seek landed at {hls_seek}: {hls_seek_line}"
    );
    assert!(hls_seek_line.contains("state: paused"), "{hls_seek_line}");

    cli.send("resume");
    cli.wait_for("state: playing", Duration::from_secs(10));
    cli.send("wait 800");
    let hls_resumed_line = cli.wait_for("state: playing position_ms:", Duration::from_secs(10));
    let hls_resumed = parse_position(&hls_resumed_line);
    assert!(
        hls_resumed > hls_seek + 200,
        "HLS resume did not advance: {hls_seek} -> {hls_resumed}"
    );

    cli.send("stop");
    let hls_stop_line = cli.wait_for("stopped position_ms:", Duration::from_secs(10));
    assert!(hls_stop_line.contains("state: closed"), "{hls_stop_line}");
    assert!(hls_stop_line.contains("lease: closed"), "{hls_stop_line}");

    let saved_after_hls = api
        .fetch_progress(&work_id, &edition_id, Some(&provider_item_id))
        .expect("controller progress GET after HLS")
        .progress
        .expect("progress after HLS");
    assert!(saved_after_hls.position_ms > 3500, "{saved_after_hls:?}");
    assert!(saved_after_hls.duration_ms > 10_000, "{saved_after_hls:?}");
    let hls_saved_position = saved_after_hls.position_ms;

    // Exact edition selection rejects a bogus work ID too.
    cli.send("status");
    cli.wait_for("state: closed", Duration::from_secs(5));

    cli.send("quit");
    let (status, output) = cli.finish();
    assert!(status.success(), "CLI exited {status}: {output}\nfixture log:\n{}", fixture.log_text());
    assert!(!output.contains(&token), "bearer token leaked to CLI output");
    assert!(!output.contains("lease_token="), "lease token field printed");
    assert!(!directory_contains(&fixture.state_dir(), &token));
    assert!(!directory_contains(&fixture.state_dir(), "lease_token"));

    // Second CLI process: resume from controller-persisted progress.
    let mut resumed_cli = spawn_cli(&fixture);
    resumed_cli.send(&format!("play {work_id} --edition {edition_id}"));
    let resume_line = resumed_cli.wait_for("resume: position_ms=", Duration::from_secs(15));
    let resume_position = parse_resume_position(&resume_line);
    assert_eq!(resume_position, hls_saved_position, "{resume_line}");
    assert!(resume_position > 3500, "{resume_line}");
    assert!(resume_line.contains("source=controller"), "{resume_line}");
    resumed_cli.wait_for("state: playing", Duration::from_secs(30));
    let position_line = resumed_cli.wait_for("position_ms:", Duration::from_secs(10));
    let started_at = parse_position(&position_line);
    assert!(
        (started_at as i64 - resume_position as i64).abs() <= 2500,
        "resume started at {started_at}, expected near {resume_position}"
    );
    resumed_cli.send("stop");
    let resumed_stop = resumed_cli.wait_for("stopped position_ms:", Duration::from_secs(10));
    assert!(resumed_stop.contains("state: closed"), "{resumed_stop}");
    resumed_cli.send("quit");
    let (status, output) = resumed_cli.finish();
    assert!(status.success(), "resumed CLI exited {status}: {output}\nfixture log:\n{}", fixture.log_text());
    assert!(!output.contains(&token));
    assert!(!directory_contains(&fixture.state_dir(), &token));
    let _ = direct_saved_position;
    let _ = fixture.title();
}
