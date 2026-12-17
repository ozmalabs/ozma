// SPDX-License-Identifier: AGPL-3.0-only
//! A Python worker on the SDK's `ozma_capability` package (sdk-b2) under
//! the supervisor: start, readiness, crash → restart, stop; and, with ABI
//! 1.1, re-adoption after a controller restart (`hello.readmit`).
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
use ozma_capability_workload::{InstanceState, LaunchSpec, SupervisorEvent};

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
        let sup = supervisor(&fix, &host, vec![spec], native_config(&fix), sup_config());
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
        assert_eq!(fix.starts("pyw").len(), 2);
    });
}

/// Controller restart with a Python worker that negotiated ABI 1.1: the
/// worker keeps running, reconnects to the new controller's socket with
/// `hello.readmit {generation, phase}`, and the new controller re-adopts it
/// (same process, same generation, health then serve; no new spawn).
#[test]
fn python_worker_readopted_after_controller_restart() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let fix = Fixture::new();
    let script = fix.path("worker.py");
    std::fs::write(&script, WORKER).unwrap();
    let digest = file_digest(&script).unwrap();
    let doc = signed(manifest("pyr", "python-process", &digest));
    let manifest_path = fix.path("pyr.capability.json");
    std::fs::write(&manifest_path, serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
    let spec = || {
        LaunchSpec::new(&digest, &py, &script)
            .arg(script.display().to_string())
            .arg(manifest_path.display().to_string())
            .arg(fix.marker("pyr").display().to_string())
            .env("PYTHONPATH", src.display().to_string())
    };
    let (pid, generation) = {
        let rt = runtime();
        let r = rt.block_on(async {
            let host = host(&fix);
            let sup = supervisor(&fix, &host, vec![spec()], native_config(&fix), sup_config());
            let s = sup.start(doc.clone()).await.unwrap();
            assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("pyr"));
            let g = s.generation.unwrap();
            assert_eq!(host.negotiated_minor("pyr", g), Some(1), "the Python SDK negotiates ABI 1.1");
            let pid = pid_of(&host, "pyr").await;
            sup.detach().await;
            (pid, g)
        });
        // The controller process ends: its tasks and sockets go away.
        rt.shutdown_timeout(Duration::from_secs(2));
        r
    };
    assert!(alive(pid), "the worker survives the controller");
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let sup = supervisor(&fix, &host, vec![spec()], native_config(&fix), sup_config());
        let s = sup.start(doc.clone()).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("pyr"));
        assert!(s.adopted, "re-adopted, not replaced: {:?}", sup.history("pyr"));
        assert_eq!((s.pid, s.generation), (Some(pid), Some(generation)));
        assert_eq!(sup.spawns("pyr").await.unwrap(), 0, "no new process");
        assert_eq!(fix.starts("pyr"), vec![pid], "exactly one worker ever started");
        assert_eq!(pid_of(&host, "pyr").await, pid, "the readmitted worker serves");
        assert!(sup.history("pyr").contains(&SupervisorEvent::Adopted { generation, pid }));
        // One connection per generation: the readmitted one is bound.
        assert!(host.connected("pyr", generation));
        sup.stop("pyr").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!alive(pid));
    });
}
