//! Cross-process join with Ozmad's development O1 endpoint. Its development
//! authority models a logical VM lease and does not spawn a worker process.
//!
//! Build the endpoint with the OzmaOS `qemu-smoke` feature, then run this test
//! with `OZMA_O1_DEV_ENDPOINT_BIN=/absolute/path/to/o1-p2-dev-endpoint`.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ozma_capability::workload::{
    BackendKind, DesiredPhase, WorkloadBackend, WorkloadDesired, WorkloadId,
};
use ozma_capability_workload::ozmad::{
    O1ControlGrantSource, O1ControlToken, O1Operation, OzmadWorkloadBackend, OzmadWorkloadBinding,
    QualifiedRef,
};

struct FixtureGrant;

impl O1ControlGrantSource for FixtureGrant {
    fn token_for(
        &mut self,
        _binding: &OzmadWorkloadBinding,
        _operation: O1Operation,
        _request_id: &str,
    ) -> Result<O1ControlToken, ozma_capability::workload::WorkloadError> {
        O1ControlToken::new(format!("ozc1_{}", "A".repeat(43)))
    }
}

struct Endpoint(Child);

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_endpoint_mode(
    binary: PathBuf,
    socket: PathBuf,
    state_dir: PathBuf,
    mode: &str,
) -> Endpoint {
    let mut child = Command::new(binary)
        .arg("--mode")
        .arg(mode)
        .arg("--socket")
        .arg(&socket)
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--expected-peer-uid")
        .arg(unsafe { libc::geteuid() }.to_string())
        .arg("--expected-peer-gid")
        .arg(unsafe { libc::getegid() }.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start Ozmad O1 development endpoint");

    let stdout = child.stdout.take().expect("endpoint stdout is piped");
    let (ready_tx, ready_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = ready_tx.send(result);
    });
    let ready = match ready_rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(line)) => line,
        Ok(Err(error)) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("reading endpoint readiness: {error}");
        }
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("endpoint readiness timeout: {error}");
        }
    };
    let expected_ready = format!("OZMA_O1_DEV_READY {}", socket.display());
    if ready.trim_end() != expected_ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!("unexpected endpoint readiness marker: {ready:?}");
    }
    Endpoint(child)
}

fn binding(artifact_digest: &str) -> OzmadWorkloadBinding {
    OzmadWorkloadBinding {
        workload_id: WorkloadId::parse("p2.grid.7").unwrap(),
        dispatch_id: "dispatch-p2-grid".into(),
        generation: 7,
        manifest_digest: "a".repeat(64),
        artifact_digest: artifact_digest.to_owned(),
        principal: QualifiedRef {
            mesh: "mesh-a".into(),
            id: "user-1".into(),
        },
        instance: QualifiedRef {
            mesh: "mesh-a".into(),
            id: "instance-1".into(),
        },
        session: QualifiedRef {
            mesh: "mesh-a".into(),
            id: "session-1".into(),
        },
        authorization_provider: QualifiedRef {
            mesh: "ozma-dev".into(),
            id: "p2-fixture".into(),
        },
    }
}

#[test]
#[ignore = "requires OzmaOS o1-p2-dev-endpoint; set OZMA_O1_DEV_ENDPOINT_BIN"]
fn actual_o1_client_replays_committed_prepare_after_backend_reopen() {
    let binary = std::env::var_os("OZMA_O1_DEV_ENDPOINT_BIN")
        .expect("set OZMA_O1_DEV_ENDPOINT_BIN to the built endpoint binary");
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.path().join("capability-control.sock");
    let endpoint_state = dir.path().join("endpoint-state");
    fs::create_dir(&endpoint_state).unwrap();
    fs::set_permissions(&endpoint_state, fs::Permissions::from_mode(0o700)).unwrap();
    let mode = std::env::var("OZMA_O1_DEV_MODE").unwrap_or_else(|_| "logical".into());
    assert!(matches!(mode.as_str(), "logical" | "native"));
    let _endpoint = start_endpoint_mode(
        PathBuf::from(binary),
        socket.clone(),
        endpoint_state.clone(),
        &mode,
    );

    let binding = binding(&"b".repeat(64));
    let adapter_dir = dir.path().join("adapter-state");
    fs::create_dir(&adapter_dir).unwrap();
    fs::set_permissions(&adapter_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let adapter_state = adapter_dir.join("state.json");
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let mut backend = OzmadWorkloadBackend::new(
        &socket,
        &adapter_state,
        Duration::from_secs(5),
        uid,
        gid,
        FixtureGrant,
    )
    .unwrap();
    backend.bind_dispatch(binding.clone()).unwrap();

    let desired = WorkloadDesired {
        id: binding.workload_id.clone(),
        revision: 1,
        backend: BackendKind::VirtualMachine,
        phase: DesiredPhase::Running,
        artifact_digest: binding.artifact_digest.clone(),
        requirements: Default::default(),
        admission_reservation_id: None,
    };
    assert!(
        backend.apply(&desired).is_err(),
        "first Prepare reply is dropped after commit"
    );
    drop(backend);

    let mut reopened = OzmadWorkloadBackend::new(
        &socket,
        &adapter_state,
        Duration::from_secs(5),
        uid,
        gid,
        FixtureGrant,
    )
    .unwrap();
    reopened.apply(&desired).unwrap();
    let observed = reopened.inspect(&binding.workload_id).unwrap();
    assert_eq!(
        observed.phase,
        ozma_capability::workload::ObservedPhase::Running
    );
    assert_eq!(observed.applied_revision, Some(1));

    let reconciliation = reopened.reconcile(&binding.workload_id).unwrap();
    assert_eq!(reconciliation["recovery"]["readmission"], "unsupported");
    assert_eq!(reconciliation["recovery"]["replacement_started"], false);

    let revoked = reopened.revoke(&binding.workload_id).unwrap();
    assert_eq!(revoked["effect"]["disposition"], "released");
    assert_eq!(
        revoked["observation"]["lifecycle"]["phase"]["phase"],
        "revoked"
    );
    reopened.cancel_launch(&binding.workload_id).unwrap();
    assert_eq!(
        reopened.inspect(&binding.workload_id).unwrap().phase,
        ozma_capability::workload::ObservedPhase::Stopped
    );

    let stopped = WorkloadDesired {
        revision: 2,
        phase: DesiredPhase::Stopped,
        ..desired
    };
    reopened.apply(&stopped).unwrap();
    assert_eq!(
        reopened.inspect(&binding.workload_id).unwrap().phase,
        ozma_capability::workload::ObservedPhase::Stopped
    );

    let audit_path = endpoint_state.join("endpoint-audit.json");
    let deadline = Instant::now() + Duration::from_secs(2);
    let audit = loop {
        let audit: serde_json::Value =
            serde_json::from_slice(&fs::read(&audit_path).unwrap()).unwrap();
        if audit["latest_operation"] == "observe" {
            break audit;
        }
        assert!(
            Instant::now() < deadline,
            "endpoint audit did not record final Observe"
        );
        thread::sleep(Duration::from_millis(10));
    };
    if let Some(evidence_path) = std::env::var_os("OZMA_O1_DEV_EVIDENCE_PATH") {
        let evidence_path = PathBuf::from(evidence_path);
        let parent = evidence_path
            .parent()
            .expect("evidence output path has a parent");
        fs::create_dir_all(parent).unwrap();
        fs::write(
            evidence_path,
            serde_json::to_vec_pretty(&audit).expect("serialize endpoint audit"),
        )
        .unwrap();
    }
    eprintln!("O1 endpoint audit: {audit}");
    let expected_mode = match mode.as_str() {
        "logical" => "qemu-smoke-synthetic-owner",
        "native" => "qemu-smoke-native-worker-host-uncontained",
        _ => unreachable!("mode was validated above"),
    };
    assert_eq!(audit["mode"], expected_mode);
    assert_eq!(audit["receipt_executed"], 9);
    assert_eq!(audit["receipt_replayed"], 1);
    assert_eq!(audit["dropped_prepare_replies"], 1);
    assert_eq!(audit["committed_start_effects"], 1);
    assert_eq!(audit["live_owner_count"], 0);
    assert_eq!(audit["fence_effects"], 1);
    assert_eq!(audit["launch_deliveries"], 1);
    if mode == "native" {
        assert_eq!(audit["worker_ready"], true);
        assert!(audit["worker_pid"].as_u64().is_some_and(|pid| pid > 0));
    }
    let restart_limitation = match mode.as_str() {
        "logical" => "same-owner endpoint restart adoption is unsupported",
        "native" => "same-owner process restart adoption remains fail-closed",
        _ => unreachable!("mode was validated above"),
    };
    assert!(
        audit["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry == restart_limitation)
    );
}

#[test]
#[ignore = "requires OzmaOS o1-p2-dev-endpoint; set OZMA_O1_DEV_ENDPOINT_BIN"]
fn actual_o1_client_drives_native_worker_readiness_revoke_and_stop() {
    let binary = PathBuf::from(
        std::env::var_os("OZMA_O1_DEV_ENDPOINT_BIN")
            .expect("set OZMA_O1_DEV_ENDPOINT_BIN to the built endpoint binary"),
    );
    assert_ne!(
        unsafe { libc::geteuid() },
        0,
        "native host mode must be unprivileged"
    );
    let artifact_digest = format!("{:x}", Sha256::digest(fs::read(&binary).unwrap()));
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.path().join("capability-control-native.sock");
    let endpoint_state = dir.path().join("native-endpoint-state");
    fs::create_dir(&endpoint_state).unwrap();
    fs::set_permissions(&endpoint_state, fs::Permissions::from_mode(0o700)).unwrap();
    let _endpoint = start_endpoint_mode(
        binary.clone(),
        socket.clone(),
        endpoint_state.clone(),
        "native",
    );

    let binding = binding(&artifact_digest);
    let adapter_dir = dir.path().join("native-adapter-state");
    fs::create_dir(&adapter_dir).unwrap();
    fs::set_permissions(&adapter_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let adapter_state = adapter_dir.join("state.json");
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let mut backend = OzmadWorkloadBackend::new(
        &socket,
        &adapter_state,
        Duration::from_secs(10),
        uid,
        gid,
        FixtureGrant,
    )
    .unwrap();
    backend.bind_dispatch(binding.clone()).unwrap();
    backend.refresh_capabilities(&binding.workload_id).unwrap();
    assert_eq!(
        backend.capabilities().enforcement(
            ozma_capability::workload::WorkloadCapability::TrustedArtifactVerification
        ),
        ozma_capability::workload::EnforcementLevel::Hard
    );
    assert_eq!(
        backend
            .capabilities()
            .enforcement(ozma_capability::workload::WorkloadCapability::ProcessTreeContainment),
        ozma_capability::workload::EnforcementLevel::Unsupported
    );

    let running = WorkloadDesired {
        id: binding.workload_id.clone(),
        revision: 1,
        backend: BackendKind::NativeProcess,
        phase: DesiredPhase::Running,
        artifact_digest: artifact_digest.clone(),
        requirements: Default::default(),
        admission_reservation_id: None,
    };
    assert!(
        backend.apply(&running).is_err(),
        "first Prepare reply is dropped after commit"
    );
    drop(backend);
    let mut backend = OzmadWorkloadBackend::new(
        &socket,
        &adapter_state,
        Duration::from_secs(10),
        uid,
        gid,
        FixtureGrant,
    )
    .unwrap();
    backend.refresh_capabilities(&binding.workload_id).unwrap();
    backend.apply(&running).unwrap();
    let observed = backend.inspect(&binding.workload_id).unwrap();
    assert_eq!(
        observed.phase,
        ozma_capability::workload::ObservedPhase::Running
    );
    assert_eq!(observed.applied_revision, Some(1));

    let audit_path = endpoint_state.join("endpoint-audit.json");
    let deadline = Instant::now() + Duration::from_secs(3);
    let started_audit = loop {
        let audit: serde_json::Value =
            serde_json::from_slice(&fs::read(&audit_path).unwrap()).unwrap();
        if audit["worker_ready"] == true && audit["latest_operation"] == "start" {
            break audit;
        }
        assert!(
            Instant::now() < deadline,
            "native worker readiness was not audited"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(started_audit["artifact_digest"], artifact_digest);
    assert_eq!(started_audit["committed_start_effects"], 1);
    assert_eq!(started_audit["launch_deliveries"], 1);
    assert_eq!(started_audit["live_owner_count"], 1);
    let worker_pid = started_audit["worker_pid"].as_u64().unwrap() as libc::pid_t;
    assert!(worker_pid > 0);

    let reconciliation = backend.reconcile(&binding.workload_id).unwrap();
    assert_eq!(reconciliation["recovery"]["readmission"], "unsupported");
    assert_eq!(reconciliation["recovery"]["replacement_started"], false);
    let revoked = backend.revoke(&binding.workload_id).unwrap();
    assert_eq!(revoked["effect"]["disposition"], "released");
    assert_eq!(
        revoked["observation"]["lifecycle"]["phase"]["phase"],
        "revoked"
    );
    backend.cancel_launch(&binding.workload_id).unwrap();
    let stopped = WorkloadDesired {
        revision: 2,
        phase: DesiredPhase::Stopped,
        ..running
    };
    backend.apply(&stopped).unwrap();
    assert_eq!(
        backend.inspect(&binding.workload_id).unwrap().phase,
        ozma_capability::workload::ObservedPhase::Stopped
    );
    assert!(
        !PathBuf::from(format!("/proc/{worker_pid}")).exists(),
        "stopped worker process must be gone"
    );

    let audit: serde_json::Value = serde_json::from_slice(&fs::read(&audit_path).unwrap()).unwrap();
    assert_eq!(audit["mode"], "qemu-smoke-native-worker-host-uncontained");
    assert_eq!(audit["worker_ready"], true);
    assert_eq!(audit["committed_start_effects"], 1);
    assert_eq!(audit["live_owner_count"], 0);
    assert_eq!(audit["fence_effects"], 1);
    assert!(audit["limitations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry.as_str().unwrap().contains("containment unsupported")));
    if let Some(evidence_path) = std::env::var_os("OZMA_O1_NATIVE_EVIDENCE_PATH") {
        let evidence_path = PathBuf::from(evidence_path);
        fs::create_dir_all(evidence_path.parent().unwrap()).unwrap();
        fs::write(
            evidence_path,
            serde_json::to_vec_pretty(&audit).expect("serialize native endpoint audit"),
        )
        .unwrap();
    }
    eprintln!("native O1 endpoint audit: {audit}");
}
