mod support;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use support::{ViewSession, Xvfb};

struct DelayedServer {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    seen: Receiver<String>,
    stop: Arc<AtomicBool>,
}

impl DelayedServer {
    fn start(delay: Duration) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind delayed server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen_tx, seen_rx) = mpsc::channel();
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = Arc::clone(&thread_requests);
                        let seen_tx = seen_tx.clone();
                        thread::spawn(move || handle(stream, delay, requests, seen_tx));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            requests,
            seen: seen_rx,
            stop,
        }
    }

    fn wait_request(&self, timeout: Duration) -> String {
        self.seen
            .recv_timeout(timeout)
            .expect("delayed server did not receive a request")
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for DelayedServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn handle(
    stream: TcpStream,
    delay: Duration,
    requests: Arc<Mutex<Vec<String>>>,
    seen: mpsc::Sender<String>,
) {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header).is_err()
            || header == "\r\n"
            || header == "\n"
            || header.is_empty()
        {
            break;
        }
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_owned();
    requests.lock().unwrap().push(path.clone());
    let _ = seen.send(path.clone());

    // Deliberately delay the response so a preempting disable arrives while
    // the read is in flight.
    thread::sleep(delay);
    let body = if path.starts_with("/history") {
        json!({
            "tenant": "demo",
            "channel": "a",
            "seq": 0,
            "rows": [
                {"id": 3, "revision": 1, "author": "Ada", "text": "a-3"},
                {"id": 4, "revision": 1, "author": "Ada", "text": "a-4"}
            ],
            "next": "older"
        })
        .to_string()
    } else {
        json!({"tenant": "demo", "channel": "a", "events": []}).to_string()
    };
    let mut stream = stream;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn assert_disable_cancels_in_flight(mode: &str) {
    let display = Xvfb::start();
    let server = DelayedServer::start(Duration::from_millis(1200));
    let mut view = ViewSession::start(&display, mode, server.port);
    view.expect_no_line(Duration::from_millis(150));

    view.send("a");
    let path = server.wait_request(Duration::from_secs(3));
    assert_eq!(path, "/history?channel=a");
    assert_eq!(server.request_count(), 1);

    // The request is still delayed on the server. Disable must cancel it
    // promptly and reply for both lines in order, without any snapshot paint.
    let started = Instant::now();
    view.send("disable");
    let cancelled = view.recv(Duration::from_millis(700));
    let disabled = view.recv(Duration::from_millis(700));
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(700),
        "disable waited for the delayed response ({elapsed:?})"
    );

    assert_eq!(cancelled["ok"], false, "{cancelled}");
    assert!(cancelled["snapshot"].is_null(), "{cancelled}");
    assert_eq!(cancelled["handoff"], true, "{cancelled}");
    assert_eq!(cancelled["error"], "disabled", "{cancelled}");

    assert_eq!(disabled["ok"], true, "{disabled}");
    assert!(disabled["snapshot"].is_null(), "{disabled}");
    assert!(disabled["anchor"].is_null(), "{disabled}");
    assert_eq!(disabled["handoff"], true, "{disabled}");
    assert_eq!(disabled["focus"], "Restore native view");

    // Wait past the delayed server's response time: the late response must
    // never produce an unsolicited reply or restore the stale snapshot.
    view.expect_no_line_while_alive(Duration::from_millis(1500));

    // State is still cleared: restoring gives an empty shell, and an explicit
    // open issues a new request (the fixture-like server is still delayed).
    let restored = view.act("restore");
    assert_eq!(restored["ok"], true, "{restored}");
    assert!(restored["snapshot"].is_null(), "{restored}");
    assert_eq!(restored["handoff"], false);
    let quit = view.act("quit");
    assert_eq!(quit["ok"], true, "{quit}");
    view.wait_success();
    assert_eq!(server.request_count(), 1);
}

#[test]
fn delayed_response_cannot_paint_after_disable_native() {
    assert_disable_cancels_in_flight("native");
}

#[test]
fn delayed_response_cannot_paint_after_disable_package() {
    assert_disable_cancels_in_flight("package");
}

fn assert_pipelined_a_disable(mode: &str) {
    let display = Xvfb::start();
    let server = DelayedServer::start(Duration::from_millis(900));
    let mut view = ViewSession::start(&display, mode, server.port);
    view.expect_no_line(Duration::from_millis(150));

    // Both lines in one write, as an automated integration client does.
    view.send_raw("{\"action\":\"a\"}\n{\"action\":\"disable\"}\n");
    let first = view.recv(Duration::from_millis(700));
    let second = view.recv(Duration::from_millis(700));
    assert_eq!(first["ok"], false, "{first}");
    assert!(
        first["snapshot"].is_null(),
        "stale snapshot published: {first}"
    );
    assert!(first["error"].is_string(), "{first}");
    assert_eq!(second["ok"], true, "{second}");
    assert!(second["snapshot"].is_null(), "{second}");
    assert_eq!(second["handoff"], true, "{second}");
    assert_eq!(second["focus"], "Restore native view");

    view.expect_no_line_while_alive(Duration::from_millis(1200));
    assert!(server.request_count() <= 1);
    let quit = view.act("quit");
    assert_eq!(quit["ok"], true, "{quit}");
    assert_eq!(quit["snapshot"], Value::Null);
    assert_eq!(quit["handoff"], true);
    view.wait_success();
}

#[test]
fn pipelined_a_disable_never_publishes_snapshot_native() {
    assert_pipelined_a_disable("native");
}

#[test]
fn pipelined_a_disable_never_publishes_snapshot_package() {
    assert_pipelined_a_disable("package");
}

#[test]
fn handoff_cancels_in_flight_request_without_new_requests() {
    let display = Xvfb::start();
    let server = DelayedServer::start(Duration::from_millis(1000));
    let mut view = ViewSession::start(&display, "native", server.port);
    view.send("a");
    assert_eq!(
        server.wait_request(Duration::from_secs(3)),
        "/history?channel=a"
    );
    let started = Instant::now();
    view.send("handoff");
    let cancelled = view.recv(Duration::from_millis(600));
    let handoff = view.recv(Duration::from_millis(600));
    assert!(started.elapsed() < Duration::from_millis(600));
    assert_eq!(cancelled["ok"], false, "{cancelled}");
    assert!(cancelled["snapshot"].is_null());
    assert_eq!(handoff["ok"], true, "{handoff}");
    assert_eq!(handoff["handoff"], true);
    assert!(handoff["snapshot"].is_null());
    view.expect_no_line_while_alive(Duration::from_millis(1200));
    assert_eq!(server.request_count(), 1, "handoff itself must not request");
    let quit = view.act("quit");
    assert_eq!(quit["ok"], true);
    assert_eq!(quit["handoff"], true);
    view.wait_success();
}
