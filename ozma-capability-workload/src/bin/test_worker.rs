// SPDX-License-Identifier: AGPL-3.0-only
//! Test fixture for the supervision tests: a Rust process capability built
//! on `ozma-capability`'s client. Not a product binary.
//!
//! `ozma-workload-test-worker <capability.json> [options]`
//!
//! * `--mode normal|no-reconnect|ignore-term|fail-health|crash-after=MS`
//! * `--marker FILE`: append `start <pid>` at start-up.
//! * `--spam BYTES`: write BYTES of log output every 50 ms.
//! * `--reconnect-for MS`: keep retrying the socket this long after losing
//!   it (default 30000); a worker re-binds after a controller restart.
//!
//! Route `GET /api/v1/wl/<capability>/<op>`: `pid`, `env` (variable names
//! and command line), `sleep?ms=N`, `disconnect` (shuts the socket down but
//! stays alive), `crash` (exits 7).

use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::client::CLIENT_MINOR;
use ozma_capability::lifecycle::LifecycleState;
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::wire::Phase;
use ozma_capability::CapabilityRuntime;
use serde_json::json;

static SOCKET_FD: AtomicI32 = AtomicI32::new(-1);

struct Worker {
    fail_health: bool,
}

#[async_trait]
impl Capability for Worker {
    async fn lifecycle(&self, phase: Phase, _cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase == Phase::Health && self.fail_health {
            return Err(HandlerError::failed("unhealthy by request"));
        }
        Ok(None)
    }

    async fn http(&self, req: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        let op = req.path.rsplit('/').next().unwrap_or_default().to_string();
        let body = match op.as_str() {
            "pid" => json!({"pid": std::process::id()}),
            "env" => {
                let keys: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
                let cmdline = std::fs::read("/proc/self/cmdline").unwrap_or_default();
                json!({"keys": keys, "cmdline": String::from_utf8_lossy(&cmdline), "cwd": std::env::current_dir().ok()})
            }
            "sleep" => {
                let ms: u64 = req
                    .query
                    .strip_prefix("ms=")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1000);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                json!({"slept": ms})
            }
            "disconnect" => {
                let fd = SOCKET_FD.load(Ordering::SeqCst);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    // SAFETY: shutting down our own socket descriptor.
                    unsafe { libc::shutdown(fd, libc::SHUT_RDWR) };
                });
                json!({"disconnecting": true})
            }
            "crash" => {
                tokio::spawn(async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    std::process::exit(7);
                });
                json!({"crashing": true})
            }
            _ => return Ok(HttpResponse::json(404, &json!({"op": op}))),
        };
        Ok(HttpResponse::json(200, &body))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // Read and remove the launch variables before anything else.
    let launch = ozma_capability::wire::take_launch_environment();
    let args: Vec<String> = std::env::args().collect();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let mode = opt("--mode").unwrap_or_else(|| "normal".into());
    if let Some(marker) = opt("--marker") {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(marker).expect("marker");
        writeln!(f, "start {}", std::process::id()).expect("marker write");
    }
    let (socket, handle) = match launch {
        Ok(v) => v,
        Err(e) => {
            eprintln!("worker: {e}");
            std::process::exit(2);
        }
    };
    if mode == "ignore-term" {
        // SAFETY: setting a signal disposition.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    }
    if let Some(ms) = mode.strip_prefix("crash-after=").and_then(|v| v.parse::<u64>().ok()) {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            eprintln!("worker: crashing as asked");
            std::process::exit(3);
        });
    }
    if let Some(bytes) = opt("--spam").and_then(|v| v.parse::<usize>().ok()) {
        std::thread::spawn(move || {
            let line = "x".repeat(bytes.max(2) - 1);
            loop {
                println!("{line}");
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
    let path = &args[1];
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(path).expect("manifest")).expect("manifest json");
    let doc = ManifestDocument::from_value(raw).expect("manifest");
    let runtime = CapabilityRuntime::new(
        Arc::new(doc.manifest.clone()),
        Arc::new(Worker {
            fail_health: mode == "fail-health",
        }),
    );
    let reconnect_for = Duration::from_millis(opt("--reconnect-for").and_then(|v| v.parse().ok()).unwrap_or(30_000));
    let mut lost_at = Instant::now();
    // After a lost ABI 1.1 connection of a registered generation, reconnect
    // with hello.readmit (the controller restarted).
    let mut readmit: Option<ozma_capability::wire::Readmit> = None;
    let mut offer_minor = CLIENT_MINOR;
    loop {
        match tokio::net::UnixStream::connect(&socket).await {
            Ok(stream) => {
                SOCKET_FD.store(stream.as_raw_fd(), Ordering::SeqCst);
                let endpoint = ozma_capability::transport::unix::framed(stream, &doc.manifest.id);
                runtime.set_offer_minor(offer_minor);
                let connected = match readmit {
                    Some(r) => runtime.reconnect_endpoint(endpoint, &handle, r).await,
                    None => runtime.connect_endpoint(endpoint, &handle).await,
                };
                match connected {
                    Ok(mut conn) => {
                        eprintln!("worker: bound generation {}{}", conn.generation, if readmit.is_some() { " (readmitted)" } else { "" });
                        offer_minor = CLIENT_MINOR;
                        let minor = conn.core.minor();
                        conn.closed().await;
                        let state = conn.state();
                        if state == Some(LifecycleState::Unregistered) {
                            eprintln!("worker: unregistered; exiting");
                            std::process::exit(0);
                        }
                        eprintln!("worker: connection lost");
                        if mode == "no-reconnect" || mode == "ignore-term" {
                            // Stay alive without the core: a stale worker.
                            std::future::pending::<()>().await;
                        }
                        use ozma_capability::wire::{Readmit, ReadmitPhase};
                        let phase = match state {
                            Some(LifecycleState::Registered) => Some(ReadmitPhase::Registered),
                            Some(LifecycleState::Serving) => Some(ReadmitPhase::Serving),
                            Some(LifecycleState::Draining) => Some(ReadmitPhase::Draining),
                            _ => None,
                        };
                        readmit = phase.filter(|_| minor >= 1).map(|phase| Readmit { generation: conn.generation, phase });
                        lost_at = Instant::now();
                    }
                    Err(e) if e.fault == ozma_capability::Fault::Unsupported => {
                        let floor = doc.manifest.contract.minor.max(if readmit.is_some() { 1 } else { 0 });
                        if offer_minor > floor {
                            offer_minor -= 1;
                            eprintln!("worker: core refused contract minor; retrying with 1.{offer_minor}");
                        } else {
                            eprintln!("worker: hello refused: {e}");
                        }
                    }
                    Err(e) => eprintln!("worker: hello refused: {e}"),
                }
            }
            Err(e) => eprintln!("worker: connect: {e}"),
        }
        if lost_at.elapsed() > reconnect_for {
            eprintln!("worker: no core; exiting");
            std::process::exit(1);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
