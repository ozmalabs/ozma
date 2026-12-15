// SPDX-License-Identifier: AGPL-3.0-only
//! A Python worker on the SDK's `ozma_capability` package (sdk-b2) under
//! the supervisor: start, readiness, crash → restart, stop.
//!
//! Python is `$OZMA_CAPABILITY_PYTHON` or the sdk-b2 venv next to this
//! worktree; the package source is `$OZMA_CAPABILITY_PYTHON_SRC` or
//! `../../sdk-b2/python/ozma-capability/src`. Prints SKIP and passes when
//! either is missing or the package does not import.
#![cfg(target_os = "linux")]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::*;
use ozma_capability_workload::native::file_digest;
use ozma_capability_workload::{InstanceState, LaunchSpec};

const WORKER: &str = r#"
import asyncio, json, os, sys
from ozma_capability import Capability

doc = json.load(open(sys.argv[1]))
with open(sys.argv[2], 'a') as f:
    f.write(f'start {os.getpid()}\n')
cap = Capability(doc)

@cap.http
async def http(exchange):
    op = exchange.path.rsplit('/', 1)[-1]
    if op == 'pid':
        body = {'pid': os.getpid()}
    elif op == 'env':
        body = {'keys': sorted(os.environ.keys())}
    else:
        body = {'op': op}
    await exchange.respond(200, [('content-type', 'application/json')], json.dumps(body).encode())

asyncio.run(cap.serve_from_environment())
"#;

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("src"));
    let (py, src) = (std::path::absolute(&py).ok()?, std::fs::canonicalize(&src).ok()?);
    if !py.exists() {
        eprintln!("SKIP: Python SDK not found (python {}, src {})", py.display(), src.display());
        return None;
    }
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability"])
        .env("PYTHONPATH", &src)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("SKIP: {} cannot import ozma_capability from {}", py.display(), src.display());
        return None;
    }
    Some((py, src))
}

#[test]
fn python_worker_start_crash_restart_stop() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let fix = Fixture::new();
    let script = fix.path("worker.py");
    std::fs::write(&script, WORKER).unwrap();
    let digest = file_digest(&script).unwrap();
    let doc = signed(manifest("pyw", "python-process", &digest));
    let manifest_path = fix.path("pyw.capability.json");
    std::fs::write(&manifest_path, serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
    let spec = LaunchSpec::new(&digest, &py, &script)
        .arg(script.display().to_string())
        .arg(manifest_path.display().to_string())
        .arg(fix.marker("pyw").display().to_string())
        .env("PYTHONPATH", src.display().to_string());
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        // Room for restarts caused by the SDK race described below.
        let mut cfg = sup_config();
        cfg.restart.max_restarts = 20;
        cfg.restart.max_backoff = Duration::from_millis(500);
        let sup = supervisor(&fix, &host, vec![spec], native_config(&fix), cfg);
        let s = sup.start(doc).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("pyw"));
        let pid = pid_of(&host, "pyw").await;
        assert_eq!(s.pid, Some(pid));
        let env = get(&host, "pyw", "env", "").await.unwrap();
        let keys: Vec<String> = serde_json::from_value(env["keys"].clone()).unwrap();
        assert!(!keys.iter().any(|k| k.starts_with("OZMA_CAPABILITY_")), "{keys:?}");
        let cmdline = String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/cmdline")).unwrap()).to_string();
        assert!(!cmdline.contains("OZMA_CAPABILITY") && !cmdline.contains("lh-"), "{cmdline}");

        // SAFETY: killing the worker this test started.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let s2 = wait_status(&sup, "pyw", 30, |x| running(x) && x.generation > s.generation).await;
        let pid2 = pid_of(&host, "pyw").await;
        assert_ne!(pid2, pid);
        assert_eq!(s2.pid, Some(pid2));
        assert!(!alive(pid));

        sup.stop("pyw").await.unwrap();
        assert_eq!(sup.status("pyw").unwrap().state, InstanceState::Stopped);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!alive(pid2));
        // Two starts are expected. The sdk-b2 Python session can close on
        // `register` when it reads it in the same buffer as the hello reply
        // ("request before hello was answered"); the supervisor then fences
        // and restarts, so under load there may be more. None survive.
        let starts = fix.starts("pyw");
        assert!(starts.len() >= 2, "{:?}", sup.history("pyw"));
        assert!(starts.iter().all(|p| !alive(*p)));
    });
}
