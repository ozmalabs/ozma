// SPDX-License-Identifier: AGPL-3.0-only
//! C4.2 gate: memory stays bounded for a large streamed payload. One test
//! in its own binary (its own process), so the peak RSS is this run's.
//!
//! A 128 MiB plaintext (with optimisations; 8 MiB in a debug build unless
//! `OZMA_C42_RSS_MIB` is set) is sealed streamed over the host connection
//! with the camera footage key, the sealed bytes go to a file, then are
//! unsealed streamed from that file; the plaintext is generated and
//! compared on the fly (SHA-256), never held whole. The peak RSS
//! (`VmHWM`) is reset after the fixture is built (`/proc/self/clear_refs`
//! 5, so the Argon2 unlock does not count) and read after each direction.
//! Results: `target/tmp/c42/rss.json`.

mod stream_support;

use std::io::{Read, Write};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use serde_json::json;
use sha2::{Digest, Sha256};
use stream_support::*;

fn status_kib(field: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    s.lines()
        .find_map(|l| l.strip_prefix(field)?.trim().strip_suffix("kB")?.trim().parse().ok())
        .unwrap_or(0)
}

/// Bound on the peak RSS growth for a streamed call, whatever its size.
const BOUND_KIB: u64 = 64 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peak_rss_is_bounded_for_a_large_streamed_payload() {
    let mib: u64 = std::env::var("OZMA_C42_RSS_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or(if cfg!(debug_assertions) { 8 } else { 128 });
    let n = mib * 1024 * 1024;
    let w = wire(true).await;
    let h = w.call("secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
    let aad = b"ozma:camera-segment:v2:chacha20poly1305:aad\0rss";
    let sealed_path = w.dir.path().join("sealed.bin");

    // Reset the high-water mark: the fixture (Argon2 at 64 MiB) is not the
    // streamed path.
    let reset = std::fs::write("/proc/self/clear_refs", "5").is_ok();
    let base = status_kib("VmHWM:");
    let rss_before = status_kib("VmRSS:");

    let mut want = Sha256::new();
    let feed = move |tx: tokio::sync::mpsc::Sender<Bytes>| {
        tokio::spawn(async move {
            let mut i = 0u64;
            while i < n {
                let len = (n - i).min(FRAME as u64);
                let chunk: Vec<u8> = (i..i + len).map(byte_at).collect();
                i += len;
                if tx.send(Bytes::from(chunk)).await.is_err() {
                    return;
                }
            }
        })
    };
    for i in (0..n).step_by(FRAME) {
        let chunk: Vec<u8> = (i..(i + FRAME as u64).min(n)).map(byte_at).collect();
        want.update(&chunk);
    }
    let want = want.finalize();

    let t = std::time::Instant::now();
    let mut file = std::fs::File::create(&sealed_path).unwrap();
    let mut sealed_len = 0u64;
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": n});
    let (head, end) = w
        .streamed("secrets.seal", args, feed, |b| {
            sealed_len += b.len() as u64;
            file.write_all(b).unwrap();
        })
        .await
        .unwrap();
    drop(file);
    assert_eq!(end, None);
    assert_eq!(head["sealed_length"].as_u64(), Some(sealed_len));
    assert_eq!(sealed_len, n + 28);
    let seal_ms = t.elapsed().as_millis() as u64;
    let after_seal = status_kib("VmHWM:");

    let t = std::time::Instant::now();
    let path = sealed_path.clone();
    let feed = move |tx: tokio::sync::mpsc::Sender<Bytes>| {
        tokio::spawn(async move {
            let mut f = std::fs::File::open(path).unwrap();
            let mut buf = vec![0u8; FRAME];
            loop {
                let k = f.read(&mut buf).unwrap();
                if k == 0 || tx.send(Bytes::copy_from_slice(&buf[..k])).await.is_err() {
                    return;
                }
            }
        })
    };
    let mut got = Sha256::new();
    let mut got_len = 0u64;
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": sealed_len});
    let (head, end) = w
        .streamed("secrets.unseal", args, feed, |b| {
            got_len += b.len() as u64;
            got.update(b);
        })
        .await
        .unwrap();
    assert_eq!(end, None);
    assert_eq!(head["plaintext_length"].as_u64(), Some(n));
    assert_eq!(got_len, n);
    assert_eq!(got.finalize(), want, "the plaintext came back");
    let unseal_ms = t.elapsed().as_millis() as u64;
    let after_unseal = status_kib("VmHWM:");

    let report = json!({
        "payload_bytes": n, "optimised": !cfg!(debug_assertions), "hwm_reset": reset,
        "vm_rss_before_kib": rss_before, "vm_hwm_base_kib": base,
        "vm_hwm_after_seal_kib": after_seal, "vm_hwm_after_unseal_kib": after_unseal,
        "peak_growth_kib": after_unseal.saturating_sub(base),
        "seal_ms": seal_ms, "unseal_ms": unseal_ms,
        "bound_kib": BOUND_KIB,
    });
    eprintln!("C4.2 RSS: {report}");
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("c42");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("rss.json"), serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    assert!(reset, "VmHWM reset (/proc/self/clear_refs) is needed for a clean figure");
    assert!(after_unseal.saturating_sub(base) < BOUND_KIB, "peak RSS grew by {} KiB for {mib} MiB", after_unseal - base);
}
