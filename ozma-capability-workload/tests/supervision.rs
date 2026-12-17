// SPDX-License-Identifier: AGPL-3.0-only
//! Supervision with real worker processes (the Rust test worker built from
//! `ozma-capability`'s client) over a real Unix socket, in temp dirs.
#![cfg(target_os = "linux")]

mod common;

use std::time::{Duration, Instant};

use common::*;
use ozma_capability::fault::Fault;
use ozma_capability::workload::{EnforcementLevel, WorkloadCapability};
use ozma_capability_workload::journal::RecordState;
use ozma_capability_workload::{
    CgroupMode, EnforcementMode, InstanceState, LogPolicy, NativeProcessBackend, LaunchRegistry, SupervisorEvent,
    WorkerUser,
};

#[test]
fn start_stop_env_and_group() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let doc = fix.rust_doc("alpha");
        let spec = fix.rust_spec("alpha", "normal", &[]).env("B4_FIXED", "fixed-value");
        let sup = supervisor(&fix, &host, vec![spec], native_config(&fix), sup_config());
        let s = sup.start(doc).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("alpha"));
        assert!(!s.adopted);
        let pid = pid_of(&host, "alpha").await;
        assert_eq!(s.pid, Some(pid));
        assert_eq!(sup.spawns("alpha").await.unwrap(), 1, "{:?}", sup.history("alpha"));

        // Launch delivery: environment only, never argv; removed by the worker.
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
        let cmdline = String::from_utf8_lossy(&cmdline);
        let handle_env = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
        let handle = String::from_utf8_lossy(&handle_env)
            .split('\0')
            .find_map(|kv| kv.strip_prefix("OZMA_CAPABILITY_LAUNCH_HANDLE=").map(str::to_string))
            .expect("delivered in the initial environment");
        assert!(handle.starts_with("lh-"));
        assert!(!cmdline.contains(&handle) && !cmdline.contains("OZMA_CAPABILITY"), "{cmdline}");
        let env = get(&host, "alpha", "env", "").await.unwrap();
        let keys: Vec<String> = serde_json::from_value(env["keys"].clone()).unwrap();
        assert!(!keys.iter().any(|k| k.starts_with("OZMA_CAPABILITY_")), "worker removed launch vars: {keys:?}");
        assert!(keys.contains(&"B4_FIXED".to_string()) && keys.contains(&"PATH".to_string()));
        // Allowlist: nothing else from the controller's environment.
        assert!(std::env::vars().count() > keys.len());
        for k in ["CARGO_PKG_NAME", "CARGO_MANIFEST_DIR", "HOME", "RUST_LOG"] {
            assert!(!keys.contains(&k.to_string()), "{k} leaked");
        }
        assert_eq!(env["cwd"].as_str().unwrap(), fix.state().join("run/alpha").display().to_string());
        // Dedicated process group.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let pgid: u32 = stat[stat.rfind(')').unwrap() + 1..].split_whitespace().nth(2).unwrap().parse().unwrap();
        assert_eq!(pgid, pid);
        // Journal records the running worker; the handle is not in Debug output.
        let views = sup.workloads().await.unwrap();
        assert_eq!(views.len(), 1);
        assert_eq!((views[0].state, views[0].pid), (RecordState::Running, Some(pid)));
        let journal = read(&fix.state().join(format!("workloads/{}.json", views[0].id.as_str())));
        assert!(journal.contains("\"state\": \"running\""));

        sup.stop("alpha").await.unwrap();
        assert_eq!(sup.status("alpha").unwrap().state, InstanceState::Stopped);
        assert!(!alive(pid));
        assert_eq!(get(&host, "alpha", "pid", "").await, Err(Fault::NotFound));
        let views = sup.workloads().await.unwrap();
        assert_eq!(views[0].state, RecordState::Stopped);
        let journal = read(&fix.state().join(format!("workloads/{}.json", views[0].id.as_str())));
        assert!(!journal.contains(&handle), "handle cleared once terminated");
        assert!(sup.history("alpha").contains(&SupervisorEvent::Stopped { generation: s.generation }));
        // A stopped capability can start again (new generation).
        let again = sup.start(fix.rust_doc("alpha")).await.unwrap();
        assert!(again.generation > s.generation);
        sup.stop("alpha").await.unwrap();
    });
}

#[test]
fn crash_restarts_with_backoff() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let mut cfg = sup_config();
        cfg.restart.initial_backoff = Duration::from_millis(100);
        cfg.restart.max_restarts = 10;
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("beta", "crash-after=400", &[])], native_config(&fix), cfg);
        let first = sup.start(fix.rust_doc("beta")).await.unwrap();
        assert_eq!(first.state, InstanceState::Running);
        let s = wait_status(&sup, "beta", 30, |s| s.restarts >= 3 && running(s)).await;
        assert!(s.generation > first.generation);
        let h = sup.history("beta");
        let delays: Vec<u64> = h
            .iter()
            .filter_map(|e| match e {
                SupervisorEvent::Backoff { delay_ms, .. } => Some(*delay_ms),
                _ => None,
            })
            .collect();
        assert_eq!(&delays[..3], &[100, 200, 400], "{h:?}");
        // The worker's socket closes as it exits; either is reported.
        assert!(
            h.iter().any(|e| matches!(e, SupervisorEvent::Exited { code: Some(3), .. } | SupervisorEvent::ConnectionLost { .. })),
            "{h:?}"
        );
        // Every restart is a new process; the previous one was confirmed gone.
        let starts = fix.starts("beta");
        assert!(starts.len() >= 4);
        for p in &starts[..starts.len() - 1] {
            assert!(!alive(*p));
        }
        sup.stop("beta").await.unwrap();
    });
}

#[test]
fn budget_exhaustion_marks_failed_and_unavailable() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let mut cfg = sup_config();
        cfg.restart.max_restarts = 2;
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("gamma", "crash-after=600", &[])], native_config(&fix), cfg);
        let first = sup.start(fix.rust_doc("gamma")).await.unwrap();
        assert_eq!(first.state, InstanceState::Running);
        let s = wait_status(&sup, "gamma", 30, |s| s.state == InstanceState::Failed).await;
        assert!(!s.available());
        assert!(s.reason.as_deref().unwrap_or_default().contains("budget"), "{s:?}");
        assert!(sup.history("gamma").contains(&SupervisorEvent::BudgetExhausted { restarts: 2 }));
        // One start plus two restarts, then nothing more.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(fix.starts("gamma").len(), 3, "{:?}", sup.history("gamma"));
        assert!(fix.starts("gamma").iter().all(|p| !alive(*p)));
        // Routes of the lost generation answer unavailable, not 404.
        assert_eq!(get(&host, "gamma", "pid", "").await, Err(Fault::Unavailable));
        sup.stop("gamma").await.unwrap();
        assert_eq!(sup.status("gamma").unwrap().state, InstanceState::Stopped);
    });
}

#[test]
fn controller_restart_readopts_without_duplicate_start() {
    init_tracing();
    let fix = Fixture::new();
    let (pid, generation) = {
        let rt = runtime();
        let r = rt.block_on(async {
            let host = host(&fix);
            let sup = supervisor(&fix, &host, vec![fix.rust_spec("delta", "normal", &[])], native_config(&fix), sup_config());
            let s = sup.start(fix.rust_doc("delta")).await.unwrap();
            assert_eq!(s.state, InstanceState::Running);
            assert_eq!(fix.starts("delta").len(), 1, "{:?}", sup.history("delta"));
            // One process manager per state dir.
            let second = NativeProcessBackend::open(native_config(&fix), LaunchRegistry::new());
            assert!(second.is_err(), "state dir must be single-owner");
            sup.detach().await;
            (s.pid.unwrap(), s.generation.unwrap())
        });
        // Controller process ends: its tasks and sockets go away.
        rt.shutdown_timeout(Duration::from_secs(2));
        r
    };
    assert!(alive(pid), "worker survives the controller");
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("delta", "normal", &[])], native_config(&fix), sup_config());
        let s = sup.start(fix.rust_doc("delta")).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("delta"));
        assert!(s.adopted);
        assert_eq!((s.pid, s.generation), (Some(pid), Some(generation)));
        assert_eq!(sup.spawns("delta").await.unwrap(), 0, "no new process");
        assert_eq!(fix.starts("delta"), vec![pid], "exactly one worker ever started");
        assert_eq!(pid_of(&host, "delta").await, pid, "the adopted worker serves");
        assert!(sup.history("delta").contains(&SupervisorEvent::Adopted { generation, pid }));
        // New generations are numbered above the adopted one.
        let other = sup.start(fix.rust_doc("delta")).await;
        assert!(other.is_err(), "already supervised");
        // Supervision continues: a crash of the adopted worker restarts it.
        get(&host, "delta", "crash", "").await.unwrap();
        let s2 = wait_status(&sup, "delta", 20, |s| running(s) && s.generation > Some(generation)).await;
        assert_ne!(s2.pid, Some(pid));
        assert!(!alive(pid));
        sup.stop("delta").await.unwrap();
    });
}

#[test]
fn stale_unverifiable_worker_is_fenced_before_replacement() {
    init_tracing();
    let fix = Fixture::new();
    // `ignore-term`: stays alive without the core, never re-binds, ignores SIGTERM.
    let spec = || fix.rust_spec("eps", "ignore-term", &[]);
    let pid = {
        let rt = runtime();
        let pid = rt.block_on(async {
            let host = host(&fix);
            let sup = supervisor(&fix, &host, vec![spec()], native_config(&fix), sup_config());
            let s = sup.start(fix.rust_doc("eps")).await.unwrap();
            sup.detach().await;
            s.pid.unwrap()
        });
        rt.shutdown_timeout(Duration::from_secs(2));
        pid
    };
    assert!(alive(pid));
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let mut cfg = sup_config();
        cfg.adopt_timeout = Duration::from_millis(1500);
        let mut native = native_config(&fix);
        native.stop_grace = Duration::from_millis(300);
        let sup = supervisor(&fix, &host, vec![spec()], native, cfg);
        let started = Instant::now();
        let s = sup.start(fix.rust_doc("eps")).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("eps"));
        assert!(!s.adopted);
        assert_ne!(s.pid, Some(pid));
        assert!(!alive(pid), "stale worker fenced");
        assert!(started.elapsed() >= Duration::from_millis(1500), "adoption was attempted first");
        let h = sup.history("eps");
        let failed = position(&h, |e| matches!(e, SupervisorEvent::AdoptionFailed { pid: p, .. } if *p == pid)).expect("adoption failed");
        let fenced = position(&h, |e| matches!(e, SupervisorEvent::Fenced { pid: Some(p), confirmed: true, .. } if *p == pid))
            .expect("fenced");
        let spawned = position(&h, |e| matches!(e, SupervisorEvent::Spawned { .. })).expect("spawned");
        assert!(failed < fenced && fenced < spawned, "fence before replacement: {h:?}");
        assert_eq!(fix.starts("eps").len(), 2);
        assert_eq!(pid_of(&host, "eps").await, s.pid.unwrap());
        sup.stop("eps").await.unwrap();
    });
}

#[test]
fn sigkill_mid_request_is_uncertain_then_restarts() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("zeta", "normal", &[])], native_config(&fix), sup_config());
        let s = sup.start(fix.rust_doc("zeta")).await.unwrap();
        let pid = pid_of(&host, "zeta").await;
        let h2 = host.clone();
        let inflight = tokio::spawn(async move { get(&h2, "zeta", "sleep", "ms=5000").await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        // SAFETY: killing the worker this test started.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let r = tokio::time::timeout(Duration::from_secs(3), inflight).await.unwrap().unwrap();
        assert_eq!(r, Err(Fault::Uncertain), "lost response is not a failure");
        let s2 = wait_status(&sup, "zeta", 20, |x| running(x) && x.generation > s.generation).await;
        let pid2 = pid_of(&host, "zeta").await;
        assert_ne!(pid2, pid);
        assert_eq!(s2.pid, Some(pid2));
        let h = sup.history("zeta");
        assert!(
            h.iter().any(|e| matches!(e, SupervisorEvent::Exited { code: Some(137), .. } | SupervisorEvent::ConnectionLost { .. })),
            "{h:?}"
        );
        sup.stop("zeta").await.unwrap();
    });
}

#[test]
fn socket_closed_but_alive_is_fenced_then_restarted() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("eta", "no-reconnect", &[])], native_config(&fix), sup_config());
        let s = sup.start(fix.rust_doc("eta")).await.unwrap();
        let pid = pid_of(&host, "eta").await;
        let h2 = host.clone();
        let inflight = tokio::spawn(async move { get(&h2, "eta", "sleep", "ms=5000").await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        get(&host, "eta", "disconnect", "").await.unwrap();
        let r = tokio::time::timeout(Duration::from_secs(3), inflight).await.unwrap().unwrap();
        assert_eq!(r, Err(Fault::Uncertain));
        let s2 = wait_status(&sup, "eta", 20, |x| running(x) && x.generation > s.generation).await;
        assert!(!alive(pid), "the disconnected worker was fenced");
        let h = sup.history("eta");
        let lost = position(&h, |e| matches!(e, SupervisorEvent::ConnectionLost { .. })).expect("{h:?}");
        let fenced = position(&h, |e| matches!(e, SupervisorEvent::Fenced { pid: Some(p), confirmed: true, .. } if *p == pid)).unwrap();
        let respawned = h.iter().rposition(|e| matches!(e, SupervisorEvent::Spawned { .. })).unwrap();
        assert!(lost < fenced && fenced < respawned, "{h:?}");
        assert_eq!(pid_of(&host, "eta").await, s2.pid.unwrap());
        sup.stop("eta").await.unwrap();
    });
}

#[test]
fn log_capture_is_rotated_and_bounded() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let policy = LogPolicy { max_bytes: 16 * 1024, keep: 2 };
        let mut native = native_config(&fix);
        native.log = policy;
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("theta", "normal", &["--spam", "2048"])], native, sup_config());
        sup.start(fix.rust_doc("theta")).await.unwrap();
        let logs = fix.state().join("logs");
        let mut peak = 0;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            peak = peak.max(ozma_capability_workload::logs::total_bytes(&logs, "theta", policy));
        }
        // keep * max for rotated files, max for the live file, plus what one
        // poll interval (100 ms, 2 lines of 2 KiB) can add, with slack.
        let bound = 3 * 16 * 1024 + 16 * 1024;
        assert!(peak <= bound, "peak {peak} > {bound}");
        assert!(logs.join("theta.log.1").exists() && logs.join("theta.log.2").exists());
        assert!(!logs.join("theta.log.3").exists());
        sup.stop("theta").await.unwrap();
    });
}

#[test]
fn enforcement_is_reported_honestly() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        // Forced process-group mode: best effort, no limits, never hard.
        let mut native = native_config(&fix);
        native.cgroup = CgroupMode::Off;
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("iota", "normal", &[])], native, sup_config());
        let r = sup.report().clone();
        assert!(matches!(r.mode, EnforcementMode::ProcessGroup { .. }));
        assert_eq!(r.enforcement(WorkloadCapability::ProcessTreeContainment), EnforcementLevel::BestEffort);
        assert_eq!(r.enforcement(WorkloadCapability::CpuMemoryLimits), EnforcementLevel::Unsupported);
        assert_eq!(r.enforcement(WorkloadCapability::FilesystemIsolation), EnforcementLevel::Unsupported);
        assert_eq!(r.evidence, Some(ozma_capability_workload::EvidenceLevel::NativeHostTested));
        assert!(r.persistence.journal_survives_controller_restart && !r.persistence.survives_host_reboot);
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["mode"]["mode"], "process_group");
        sup.start(fix.rust_doc("iota")).await.unwrap();
        sup.stop("iota").await.unwrap();
        sup.detach().await;
    });
}

#[test]
fn cgroup_leaf_when_delegated_else_best_effort() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let sup = supervisor(&fix, &host, vec![fix.rust_spec("kappa", "normal", &[])], native_config(&fix), sup_config());
        let report = sup.report().clone();
        let s = sup.start(fix.rust_doc("kappa")).await.unwrap();
        let pid = s.pid.unwrap();
        match &report.mode {
            EnforcementMode::Cgroup2 { base, .. } => {
                let own = read(std::path::Path::new(&format!("/proc/{pid}/cgroup")));
                let views = sup.workloads().await.unwrap();
                let leaf_path = views[0].cgroup.clone().expect("recorded leaf");
                let leaf = leaf_path.file_name().unwrap().to_str().unwrap().to_string();
                assert!(leaf.starts_with("ozma-wl-") && leaf.ends_with(&format!("-capability.kappa.{}", s.generation.unwrap())));
                assert!(own.trim_end().ends_with(&leaf), "{own}");
                assert!(base.join(&leaf).exists());
                // Same UID: containment is best effort, never hard.
                assert_eq!(report.enforcement(WorkloadCapability::ProcessTreeContainment), EnforcementLevel::BestEffort);
                sup.stop("kappa").await.unwrap();
                assert!(!base.join(&leaf).exists(), "leaf removed after stop");
            }
            EnforcementMode::ProcessGroup { reason } => {
                eprintln!("SKIP cgroup path: {reason}; best effort reported");
                assert_eq!(report.enforcement(WorkloadCapability::ProcessTreeContainment), EnforcementLevel::BestEffort);
                assert_eq!(report.enforcement(WorkloadCapability::CpuMemoryLimits), EnforcementLevel::Unsupported);
                sup.stop("kappa").await.unwrap();
            }
            EnforcementMode::Unsupported { .. } => unreachable!(),
        }
    });
}

/// A delegated, empty base (here: a fresh child of the user manager's
/// cgroup) lets the backend enable controllers and apply limits.
#[test]
fn cgroup_limits_in_delegated_subtree() {
    init_tracing();
    let Some(base) = delegated_base() else {
        eprintln!("SKIP: no writable delegated cgroup v2 subtree");
        return;
    };
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let mut native = native_config(&fix);
        native.cgroup = CgroupMode::Delegated(base.clone());
        let mut spec = fix.rust_spec("lambda", "normal", &[]);
        spec.limits.memory_max_bytes = Some(256 * 1024 * 1024);
        spec.limits.pids_max = Some(64);
        spec.limits.cpu_max_us = Some((50_000, 100_000));
        let sup = supervisor(&fix, &host, vec![spec], native, sup_config());
        let report = sup.report().clone();
        let EnforcementMode::Cgroup2 { controllers, .. } = &report.mode else {
            eprintln!("SKIP: delegated base unusable: {:?}", report.mode);
            let _ = std::fs::remove_dir(&base);
            return;
        };
        eprintln!("delegated base {} controllers {controllers:?}", base.display());
        let s = sup.start(fix.rust_doc("lambda")).await.unwrap();
        assert_eq!(s.state, InstanceState::Running, "{:?}", sup.history("lambda"));
        let leaf = sup.workloads().await.unwrap()[0].cgroup.clone().expect("recorded leaf");
        assert_eq!(leaf.parent(), Some(base.as_path()));
        if controllers.iter().any(|c| c == "memory") {
            assert_eq!(read(&leaf.join("memory.max")).trim(), (256 * 1024 * 1024).to_string());
            // Same UID: limits are best effort, never hard.
            assert_eq!(report.enforcement(WorkloadCapability::CpuMemoryLimits), EnforcementLevel::BestEffort);
        }
        if controllers.iter().any(|c| c == "pids") {
            assert_eq!(read(&leaf.join("pids.max")).trim(), "64");
        }
        if controllers.iter().any(|c| c == "cpu") {
            assert_eq!(read(&leaf.join("cpu.max")).trim(), "50000 100000");
        }
        sup.stop("lambda").await.unwrap();
        assert!(!leaf.exists());
    });
    let _ = std::fs::remove_dir(&base);
}

fn delegated_base() -> Option<std::path::PathBuf> {
    let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let rel = own.lines().find_map(|l| l.strip_prefix("0::"))?.trim_start_matches('/').to_string();
    let mine = std::path::Path::new("/sys/fs/cgroup").join(rel);
    let parent = mine.parent()?;
    let probe = parent.join(format!("ozma-b4-test-{}-{}", std::process::id(), fastrand()));
    std::fs::create_dir(&probe).ok()?;
    Some(probe)
}

fn fastrand() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 % 1_000_000
}

#[test]
fn dedicated_user_fails_closed_without_privilege() {
    init_tracing();
    // SAFETY: no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("SKIP: running as root");
        return;
    }
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let mut spec = fix.rust_spec("mu", "normal", &[]);
        spec.user = Some(WorkerUser { uid: 65534, gid: 65534 });
        let sup = supervisor(&fix, &host, vec![spec], native_config(&fix), sup_config());
        let s = sup.start(fix.rust_doc("mu")).await.unwrap();
        assert_eq!(s.state, InstanceState::Failed);
        assert!(s.reason.unwrap().contains("dedicated"));
        assert!(fix.starts("mu").is_empty(), "nothing ran");
    });
}

#[test]
fn artifact_digest_mismatch_is_refused() {
    init_tracing();
    let fix = Fixture::new();
    let rt = runtime();
    rt.block_on(async {
        let host = host(&fix);
        let script = fix.path("other.bin");
        std::fs::write(&script, b"not the worker").unwrap();
        // Spec claims the worker's digest but verifies another file.
        let mut spec = fix.rust_spec("nu", "normal", &[]);
        spec.verify = script;
        let sup = supervisor(&fix, &host, vec![spec], native_config(&fix), sup_config());
        let s = sup.start(fix.rust_doc("nu")).await.unwrap();
        assert_eq!(s.state, InstanceState::Failed, "{:?}", sup.history("nu"));
        assert!(fix.starts("nu").is_empty());
    });
}
