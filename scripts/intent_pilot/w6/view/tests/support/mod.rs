#![allow(dead_code)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

static DISPLAY_COUNTER: AtomicU32 = AtomicU32::new(0);

pub struct Xvfb {
    child: Child,
    number: u32,
}

impl Xvfb {
    pub fn start() -> Self {
        let pid = std::process::id();
        let base = 200 + (pid % 600);
        for _ in 0..120 {
            let slot = DISPLAY_COUNTER.fetch_add(1, Ordering::SeqCst);
            let number = 100 + ((base as u32 + slot * 37) % 800);
            let lock = format!("/tmp/.X{number}-lock");
            if std::path::Path::new(&lock).exists() {
                continue;
            }
            let child = match Command::new("Xvfb")
                .args([
                    &format!(":{number}"),
                    "-screen",
                    "0",
                    "1024x768x24",
                    "-nolisten",
                    "tcp",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child,
                Err(error) => panic!("unable to start Xvfb: {error}"),
            };
            let socket = format!("/tmp/.X11-unix/X{number}");
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut child = child;
            let mut ready = false;
            while Instant::now() < deadline {
                if std::path::Path::new(&socket).exists() {
                    ready = true;
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            if ready {
                return Self { child, number };
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        panic!("could not start Xvfb on any display");
    }

    pub fn name(&self) -> String {
        format!(":{}", self.number)
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct FixtureBridge {
    child: Child,
    port: u16,
    stdout: BufReader<std::process::ChildStdout>,
}

impl FixtureBridge {
    pub fn start() -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/w6_fixture_bridge.py");
        let mut child = Command::new("python3")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start W6 fixture bridge");
        let stdout = child.stdout.take().expect("fixture stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("fixture port line");
        let value: Value = serde_json::from_str(&line).expect("fixture port JSON");
        let port = value["port"].as_u64().expect("port number") as u16;
        Self {
            child,
            port,
            stdout: reader,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn requests(&mut self) -> Vec<String> {
        let stdin = self.child.stdin.as_mut().expect("fixture stdin");
        stdin.write_all(b"requests\n").expect("write requests");
        stdin.flush().expect("flush requests");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read request log");
        serde_json::from_str(&line).expect("request log JSON")
    }
}

impl Drop for FixtureBridge {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"quit\n");
            let _ = stdin.flush();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_w6-view")
}

pub struct ViewSession {
    child: Child,
    lines: Receiver<String>,
    pub stderr: Option<std::process::ChildStderr>,
}

impl ViewSession {
    pub fn start(display: &Xvfb, mode: &str, port: u16) -> Self {
        let mut child = Command::new(binary())
            .args(["--mode", mode, "--port", &port.to_string()])
            .env("DISPLAY", display.name())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn w6-view");
        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take();
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            stderr,
        }
    }

    pub fn close_stdin(&mut self) {
        self.child.stdin.take();
    }

    pub fn send_raw(&mut self, text: &str) {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        stdin.write_all(text.as_bytes()).expect("write action");
        stdin.flush().expect("flush action");
    }

    pub fn send(&mut self, action: &str) {
        let line = format!("{}\n", json!({"action": action}));
        self.send_raw(&line);
    }

    pub fn recv(&self, timeout: Duration) -> Value {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("reply is not JSON: {error}: {line:?}")),
            Err(RecvTimeoutError::Timeout) => panic!("timed out waiting for reply line"),
            Err(RecvTimeoutError::Disconnected) => panic!("w6-view stdout closed before reply"),
        }
    }

    pub fn recv_default(&self) -> Value {
        self.recv(Duration::from_secs(5))
    }

    pub fn expect_no_line(&self, wait: Duration) {
        match self.lines.recv_timeout(wait) {
            Ok(line) => panic!("unexpected extra stdout line: {line}"),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {}
        }
    }

    pub fn expect_no_line_while_alive(&self, wait: Duration) {
        match self.lines.recv_timeout(wait) {
            Ok(line) => panic!("unexpected extra stdout line: {line}"),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("stdout closed unexpectedly"),
        }
    }

    pub fn act(&mut self, action: &str) -> Value {
        self.send(action);
        self.recv_default()
    }

    pub fn wait_success(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait().expect("wait for w6-view") {
                Some(status) => {
                    assert!(status.success(), "w6-view exited with {status}");
                    return status;
                }
                None if Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    panic!("w6-view did not exit");
                }
                None => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    pub fn read_stderr(&mut self) -> String {
        let mut buf = Vec::new();
        if let Some(stderr) = self.stderr.as_mut() {
            let _ = stderr.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    }
}

impl Drop for ViewSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
