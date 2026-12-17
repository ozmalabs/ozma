// SPDX-License-Identifier: AGPL-3.0-only
//! Streamed calls to a core method through a real connection (C4.2): the
//! call's body reaches the core service whole, every time. The client used
//! to start the body pump before the call frame was written, so under load
//! a body frame could reach the core before the call that opens its stream
//! and be dropped, leaving the core waiting for a body that never ended.

mod common;

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::Capability;
use ozma_capability::client::{CallOptions, RpcReply, StreamCall};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CoreCall, CoreReply, CoreService, HostConfig};
use ozma_capability::session::{Chunk, ChunkStream};
use ozma_capability::set::CoreDescriptor;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use common::{host_with, minimal, signed};

const CORE: &str = "org.ozma.controller.core";

/// Counts a streamed body's bytes; answers `{n}` after its close.
struct Counting;

#[async_trait]
impl CoreService for Counting {
    async fn call(&self, _call: CoreCall) -> Result<Value, FaultError> {
        Err(FaultError::new(Fault::Unsupported, "streamed only"))
    }

    async fn call_streamed(&self, call: CoreCall, body: Option<ChunkStream>, _response_stream: bool) -> Result<CoreReply, FaultError> {
        let mut body = body.ok_or_else(|| FaultError::new(Fault::InvalidRequest, "no body"))?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(call.timeout_ms);
        let mut n = 0usize;
        loop {
            match body.recv_until(deadline).await {
                Some(Chunk::Data(b)) => n += b.len(),
                Some(Chunk::Close(None)) => return Ok(CoreReply::Value(json!({"n": n}))),
                _ => return Err(FaultError::new(Fault::Uncertain, format!("body incomplete after {n} bytes"))),
            }
        }
    }
}

struct Idle;
impl Capability for Idle {}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_core_call_bodies_arrive_whole() {
    let core = CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 1},
        "contracts": [{"contract": CORE, "major": 1, "minor": 0}],
        "topics": [], "reserved_routes": []
    }))
    .unwrap();
    let host = host_with(HostConfig::new(core), Arc::new(Counting));
    let mut m = minimal("caller");
    m["contract"] = json!({"major": 1, "minor": 1});
    m["requires"] = json!([{"contract": CORE, "major": 1, "min_minor": 0, "methods": ["count"]}]);
    let t = host.admit(&signed(m)).unwrap();
    let conn = host.connect_in_process(&t, Arc::new(Idle)).await.unwrap();
    host.activate(&t).await.unwrap();
    let mut calls = Vec::new();
    for i in 0..64 {
        let c = conn.core.clone();
        calls.push(tokio::spawn(async move {
            let mut ok = 0;
            for _ in 0..8 {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    for _ in 0..3 {
                        let _ = tx.send(Bytes::from_static(b"0123456789")).await;
                    }
                });
                let r = c
                    .call_stream(CORE, 1, "count", json!({"i": i}), StreamCall {
                        body: Some(rx),
                        response_stream: false,
                        options: CallOptions { timeout_ms: Some(3_000), ..Default::default() },
                    })
                    .await;
                match r {
                    Ok(RpcReply::Value(v)) if v == json!({"n": 30}) => ok += 1,
                    other => panic!("call {i}: {other:?}"),
                }
            }
            ok
        }));
    }
    let mut total = 0;
    for c in calls {
        total += c.await.unwrap();
    }
    assert_eq!(total, 64 * 8);
}
