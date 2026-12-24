// SPDX-License-Identifier: AGPL-3.0-only
//! Capability-end hello negotiation (revision 5): bounded fallback on one
//! connection and across reconnects, at every supported minor and manifest
//! floor, failed handshakes, and ABI 1.1 readmission.

mod common;

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ozma_capability::capability::Capability;
use ozma_capability::client::{CapabilityRuntime, CLIENT_MINOR};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{HelloRefusal, HostConfig, NoCoreService};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::protocol::MAX_HELLO_ATTEMPTS;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::transport::{self, Endpoint};
use ozma_capability::wire::{Readmit, ReadmitPhase};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use common::{host_with, minimal, signed};

struct Nothing;

impl Capability for Nothing {}

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_TIMEOUT, future)
        .await
        .expect("negotiation test operation timed out")
}

async fn read_frame(stream: &mut tokio::net::UnixStream) -> std::io::Result<Value> {
    let mut prefix = [0u8; 4];
    stream.read_exact(&mut prefix).await?;
    let mut body = vec![0u8; u32::from_be_bytes(prefix) as usize];
    stream.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

async fn write_frame(stream: &mut tokio::net::UnixStream, value: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    stream.write_all(&bytes).await
}

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

fn manifest_doc(floor: u32) -> ManifestDocument {
    let mut m = minimal("probe");
    m["contract"] = json!({"major": 1, "minor": floor});
    signed(m)
}

/// The offers the single-endpoint strategy makes from `CLIENT_MINOR` down to
/// `floor`, including the final floor attempt.
fn expected_offers(floor: u32) -> Vec<u32> {
    let mut offers = Vec::new();
    let mut minor = CLIENT_MINOR.max(floor);
    let mut attempts = 0;
    loop {
        attempts += 1;
        offers.push(minor);
        if minor == floor || attempts >= MAX_HELLO_ATTEMPTS {
            return offers;
        }
        let highest = minor - 1;
        let remaining = MAX_HELLO_ATTEMPTS - attempts;
        minor = highest.min(floor + remaining - 1);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SeenHello {
    minor: u32,
    readmit: bool,
}

#[derive(Debug, Clone, Copy)]
enum FakeMode {
    AcceptAt(u32),
    Refuse,
    Deny,
    WrongCapability,
}

fn hello_ok(request_id: &str, minor: u32, readmit: bool, capability: &str) -> Value {
    let mut ok = json!({
        "contract": {"major": 1, "minor": minor},
        "capability": capability,
        "generation": 1,
        "max_frame_bytes": 65536,
        "receipt_ttl_ms": 600000,
        "stream_window": 8,
    });
    if minor >= 2 {
        ok["core_receipts"] = json!("kept");
    }
    if readmit {
        ok["readmitted"] = json!(true);
        ok["phase"] = json!("registered");
        ok["core_receipts"] = json!("kept");
    }
    json!({"protocol_version": 1, "request_id": request_id, "result": {"Ok": ok}})
}

fn hello_err(request_id: &str, fault: &str) -> Value {
    json!({"protocol_version": 1, "request_id": request_id, "result": {"Err": fault}})
}

async fn fake_core(core_end: Endpoint, mode: FakeMode, seen: Arc<Mutex<Vec<SeenHello>>>) {
    let Endpoint { tx, mut rx } = core_end;
    while let Some(Ok(body)) = rx.recv().await {
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            break;
        };
        if v["operation"] != "hello" {
            continue;
        }
        let request_id = v["request_id"].as_str().unwrap_or_default().to_string();
        let minor = v["payload"]["contract"]["minor"]
            .as_u64()
            .unwrap_or_default() as u32;
        let readmit = v["payload"].get("readmit").is_some_and(|r| !r.is_null());
        seen.lock().unwrap().push(SeenHello { minor, readmit });
        let response = match mode {
            FakeMode::Refuse => hello_err(&request_id, "unsupported"),
            FakeMode::Deny => hello_err(&request_id, "denied"),
            FakeMode::WrongCapability => hello_ok(&request_id, minor, readmit, "other"),
            FakeMode::AcceptAt(core) if minor <= core => {
                hello_ok(&request_id, minor, readmit, "probe")
            }
            FakeMode::AcceptAt(_) => hello_err(&request_id, "unsupported"),
        };
        let bytes = serde_json::to_vec(&response).unwrap();
        if tx.send(bytes).await.is_err() {
            break;
        }
    }
}

async fn connect_fake(
    doc: &ManifestDocument,
    mode: FakeMode,
) -> (
    Result<ozma_capability::client::Connection, FaultError>,
    Vec<SeenHello>,
) {
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
    let (core_end, cap_end) = transport::in_process();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let task = tokio::spawn(fake_core(core_end, mode, seen.clone()));
    let result = bounded(runtime.connect_endpoint(cap_end, "lh-test-handle-0001")).await;
    task.abort();
    let seen = seen.lock().unwrap().clone();
    (result, seen)
}

fn minors(seen: &[SeenHello]) -> Vec<u32> {
    seen.iter().map(|h| h.minor).collect()
}

fn expected_negotiation(floor: u32, core: u32) -> Option<(u32, Vec<u32>)> {
    let offers = expected_offers(floor);
    let accepted = offers.iter().copied().find(|&offer| offer <= core)?;
    let sent: Vec<u32> = offers
        .iter()
        .copied()
        .take_while(|&offer| offer >= accepted)
        .collect();
    Some((accepted, sent))
}

#[tokio::test]
async fn endpoint_negotiation_matrix_covers_all_supported_minors_and_floors() {
    let docs: Vec<ManifestDocument> = (0..=CLIENT_MINOR).map(manifest_doc).collect();
    for floor in 0..=CLIENT_MINOR {
        for core in 0..=CLIENT_MINOR {
            let (result, seen) =
                connect_fake(&docs[floor as usize], FakeMode::AcceptAt(core)).await;
            assert!(
                seen.len() <= MAX_HELLO_ATTEMPTS as usize,
                "floor {floor} core {core}: {seen:?}"
            );
            match expected_negotiation(floor, core) {
                Some((expected, sent)) => {
                    let conn = result.unwrap_or_else(|e| panic!("floor {floor} core {core}: {e}"));
                    assert_eq!(conn.core.minor(), expected, "floor {floor} core {core}");
                    assert_eq!(minors(&seen), sent, "floor {floor} core {core}");
                    if core >= 1 {
                        assert!(
                            expected >= 1,
                            "floor {floor} core {core} skipped ABI 1.1: {expected}"
                        );
                    }
                }
                None => {
                    let err = match result {
                        Ok(conn) => panic!(
                            "floor {floor} core {core} must fail, negotiated 1.{}",
                            conn.core.minor()
                        ),
                        Err(e) => e,
                    };
                    assert_eq!(
                        err.fault,
                        Fault::Unsupported,
                        "floor {floor} core {core}: {err}"
                    );
                    assert_eq!(
                        minors(&seen),
                        expected_offers(floor),
                        "floor {floor} core {core}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn endpoint_negotiates_down_against_real_host_at_all_minors() {
    for core in 0..=CLIENT_MINOR {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.sock");
        let host = host_with(HostConfig::new(core_at(core)), Arc::new(NoCoreService));
        let doc = manifest_doc(0);
        let ticket = host.admit(&doc).unwrap();
        let listener = host.serve_unix(&socket).unwrap();
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let endpoint = transport::unix::framed(stream, "probe");
        let conn = bounded(runtime.connect_endpoint(endpoint, &ticket.launch_handle))
            .await
            .unwrap();
        let (expected, _) = expected_negotiation(0, core).unwrap();
        assert_eq!(conn.core.minor(), expected, "core 1.{core}");
        assert_eq!(
            host.negotiated_minor("probe", ticket.generation),
            Some(expected),
            "core 1.{core}"
        );
        listener.abort();
    }
}

#[tokio::test]
async fn unix_connect_negotiates_highest_supported_minor_at_all_minors() {
    common::init_tracing();
    for core in 0..=CLIENT_MINOR {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.sock");
        let host = host_with(HostConfig::new(core_at(core)), Arc::new(NoCoreService));
        let doc = manifest_doc(0);
        let ticket = host.admit(&doc).unwrap();
        let listener = host.serve_unix(&socket).unwrap();
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
        let conn = bounded(runtime.connect_unix(&socket, &ticket.launch_handle))
            .await
            .unwrap();
        assert_eq!(conn.core.minor(), core, "core 1.{core}");
        assert_eq!(
            host.negotiated_minor("probe", ticket.generation),
            Some(core),
            "core 1.{core}"
        );
        listener.abort();
    }
}

#[tokio::test]
async fn unix_connect_recovers_from_revision4_close_at_every_minor() {
    for core in 0..=CLIENT_MINOR {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.sock");
        let mut config = HostConfig::new(core_at(core));
        config.hello_refusal = HelloRefusal::Close;
        let host = host_with(config, Arc::new(NoCoreService));
        let doc = manifest_doc(0);
        let ticket = host.admit(&doc).unwrap();
        let listener = host.serve_unix(&socket).unwrap();
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
        let conn = bounded(runtime.connect_unix(&socket, &ticket.launch_handle))
            .await
            .unwrap();
        assert_eq!(conn.core.minor(), core, "revision 4 close, core 1.{core}");
        assert_eq!(
            host.negotiated_minor("probe", ticket.generation),
            Some(core),
            "revision 4 close, core 1.{core}"
        );
        listener.abort();
    }
}

#[tokio::test]
async fn reconnect_endpoint_negotiates_down_with_readmit_at_every_attempt() {
    let doc = manifest_doc(0);
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
    let (core_end, cap_end) = transport::in_process();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let task = tokio::spawn(fake_core(core_end, FakeMode::AcceptAt(1), seen.clone()));
    let readmit = Readmit {
        generation: 1,
        phase: ReadmitPhase::Serving,
    };
    let conn = bounded(runtime.reconnect_endpoint(cap_end, "lh-test-handle-0001", readmit))
        .await
        .unwrap();
    assert_eq!(conn.core.minor(), 1);
    assert_eq!(conn.generation, 1);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(minors(&seen), vec![6, 3, 2, 1]);
    assert!(
        seen.iter().all(|h| h.readmit),
        "every retry carries readmit: {seen:?}"
    );
    assert!(seen.len() <= MAX_HELLO_ATTEMPTS as usize);
    task.abort();
}

#[tokio::test]
async fn reconnect_endpoint_respects_manifest_floor() {
    let doc = manifest_doc(4);
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
    let (core_end, cap_end) = transport::in_process();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let task = tokio::spawn(fake_core(core_end, FakeMode::AcceptAt(4), seen.clone()));
    let readmit = Readmit {
        generation: 1,
        phase: ReadmitPhase::Registered,
    };
    let conn = bounded(runtime.reconnect_endpoint(cap_end, "lh-test-handle-0001", readmit))
        .await
        .unwrap();
    assert_eq!(conn.core.minor(), 4);
    assert_eq!(conn.generation, 1);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(minors(&seen), vec![6, 5, 4]);
    assert!(seen.iter().all(|h| h.readmit));
    task.abort();
}

#[tokio::test]
async fn failed_handshake_never_exceeds_protocol_attempts() {
    let doc = manifest_doc(0);
    let (result, seen) = connect_fake(&doc, FakeMode::Refuse).await;
    let err = result
        .err()
        .expect("an all-unsupported handshake must fail");
    assert_eq!(err.fault, Fault::Unsupported);
    assert_eq!(minors(&seen), vec![6, 2, 1, 0]);
    assert_eq!(
        seen.len(),
        MAX_HELLO_ATTEMPTS as usize,
        "never send a fifth hello"
    );
}

#[tokio::test]
async fn denied_handshake_does_not_retry() {
    let doc = manifest_doc(0);
    let (result, seen) = connect_fake(&doc, FakeMode::Deny).await;
    let err = result.err().expect("a denied handshake must fail");
    assert_eq!(err.fault, Fault::Denied);
    assert_eq!(minors(&seen), vec![6]);
    assert!(seen.len() <= MAX_HELLO_ATTEMPTS as usize);
}

#[tokio::test]
async fn misbound_handshake_fails_once() {
    let doc = manifest_doc(0);
    let (result, seen) = connect_fake(&doc, FakeMode::WrongCapability).await;
    let err = result.err().expect("a misbound hello result must fail");
    assert_eq!(err.fault, Fault::Denied);
    assert_eq!(minors(&seen), vec![6]);
    assert!(seen.len() <= MAX_HELLO_ATTEMPTS as usize);
}

#[tokio::test]
async fn unix_connect_uses_fresh_closed_transports_on_open_socket_host() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("open.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicUsize::new(0));
    let offers = Arc::new(Mutex::new(Vec::new()));
    let accept = {
        let connections = connections.clone();
        let closed = closed.clone();
        let offers = offers.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                connections.fetch_add(1, Ordering::SeqCst);
                let closed = closed.clone();
                let offers = offers.clone();
                tokio::spawn(async move {
                    loop {
                        let mut prefix = [0u8; 4];
                        if stream.read_exact(&mut prefix).await.is_err() {
                            break;
                        }
                        let length = u32::from_be_bytes(prefix) as usize;
                        let mut body = vec![0u8; length];
                        if stream.read_exact(&mut body).await.is_err() {
                            break;
                        }
                        let v: Value = serde_json::from_slice(&body).unwrap();
                        let request_id = v["request_id"].as_str().unwrap_or_default();
                        let minor = v["payload"]["contract"]["minor"]
                            .as_u64()
                            .unwrap_or_default() as u32;
                        offers.lock().unwrap().push(minor);
                        let response = if minor <= 2 {
                            hello_ok(request_id, minor, false, "probe")
                        } else {
                            hello_err(request_id, "unsupported")
                        };
                        let bytes = serde_json::to_vec(&response).unwrap();
                        if stream
                            .write_all(&(bytes.len() as u32).to_be_bytes())
                            .await
                            .is_err()
                        {
                            break;
                        }
                        if stream.write_all(&bytes).await.is_err() {
                            break;
                        }
                        // The open-socket host keeps the connection unbound
                        // and waits for another hello or EOF; the client must
                        // close it after each explicit refusal and after drop.
                        if minor <= 2 {
                            continue;
                        }
                    }
                    closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        })
    };
    let doc = manifest_doc(0);
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
    let conn = bounded(runtime.connect_unix(&socket, "lh-test-handle-0001"))
        .await
        .unwrap();
    assert_eq!(conn.core.minor(), 2);
    assert_eq!(offers.lock().unwrap().as_slice(), &[6, 5, 4, 3, 2]);
    assert_eq!(
        connections.load(Ordering::SeqCst),
        5,
        "one fresh connection per refusal"
    );
    // The four refused sockets are closed by the client even though the open
    // socket host never closed them; only the accepted connection remains.
    bounded(async {
        loop {
            if closed.load(Ordering::SeqCst) == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    drop(conn);
    accept.abort();
}

#[tokio::test]
async fn unix_unregister_flushes_final_reply_and_closes() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("unregister.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let hello = read_frame(&mut stream).await.unwrap();
        let hello_id = hello["request_id"].as_str().unwrap();
        let minor = hello["payload"]["contract"]["minor"].as_u64().unwrap() as u32;
        write_frame(&mut stream, &hello_ok(hello_id, minor, false, "probe"))
            .await
            .unwrap();
        for (id, phase) in [
            ("reg", "register"),
            ("health", "health"),
            ("serve", "serve"),
        ] {
            let payload = if phase == "register" {
                json!({"phase": phase, "generation": 1, "timeout_ms": 1000, "leases": []})
            } else {
                json!({"phase": phase, "generation": 1, "timeout_ms": 1000})
            };
            let request = json!({
                "protocol_version": 1,
                "request_id": id,
                "operation": "lifecycle",
                "payload": payload,
            });
            write_frame(&mut stream, &request).await.unwrap();
            let reply = read_frame(&mut stream).await.unwrap();
            assert_eq!(reply["request_id"], id);
            assert!(reply["result"].get("Ok").is_some(), "{reply}");
        }
        write_frame(
            &mut stream,
            &json!({
                "protocol_version": 1,
                "request_id": "unregister",
                "operation": "lifecycle",
                "payload": {"phase": "unregister", "generation": 1, "timeout_ms": 1000},
            }),
        )
        .await
        .unwrap();
        let reply = read_frame(&mut stream).await.unwrap();
        assert_eq!(reply["request_id"], "unregister");
        assert!(
            reply["result"].get("Ok").is_some(),
            "final unregister reply lost: {reply}"
        );
        let mut byte = [0u8; 1];
        let n = stream.read(&mut byte).await.unwrap();
        assert_eq!(n, 0, "client closes the socket after the final reply");
    });
    let doc = manifest_doc(0);
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), Arc::new(Nothing));
    let conn = bounded(runtime.connect_unix(&socket, "lh-test-handle-0001"))
        .await
        .unwrap();
    assert_eq!(conn.core.minor(), 6);
    bounded(server).await.unwrap();
}

#[tokio::test]
async fn endpoint_stops_at_manifest_floor_when_core_is_too_old() {
    let doc = manifest_doc(4);
    let (result, seen) = connect_fake(&doc, FakeMode::AcceptAt(3)).await;
    let err = result
        .err()
        .expect("a core below the manifest floor must fail");
    assert_eq!(err.fault, Fault::Unsupported);
    assert_eq!(
        minors(&seen),
        vec![6, 5, 4],
        "never offer below the manifest minimum"
    );
    assert!(seen.len() <= MAX_HELLO_ATTEMPTS as usize);
}
