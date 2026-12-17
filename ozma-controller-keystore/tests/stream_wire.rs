// SPDX-License-Identifier: AGPL-3.0-only
//! C4.2 gate: streamed `secrets.seal` / `secrets.unseal` over a real host
//! connection (wire codec, stream windows and acknowledgements), and
//! interop with Python's v2 camera segments (`camera_recording.py`).
//!
//! * Sizes 0 B, 1 B, 16 KiB, 16 KiB + 1, 200 KiB and 5 MiB for both
//!   profiles (camera `cameras.footage`/`footage` and the policy profile):
//!   streamed seal, streamed unseal, single-shot unseal of a streamed value
//!   that fits.
//! * Python seals a 200 KiB (and a 3 MiB) v2 segment, Rust unseals it
//!   streamed; Rust seals streamed, Python's `_decrypt_segment` opens it,
//!   and Python with the Rust nonce writes the identical file.
//! * Truncated, reordered and tampered streams fail closed over the wire:
//!   a fault, no streamed answer.
//!
//! Results: `target/tmp/c42/wire.json`.

mod stream_support;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_capability::fault::Fault;
use serde_json::{json, Map, Value};
use stream_support::*;

const PROFILE: &[u8] = b"ozma:camera-segment:v2:chacha20poly1305:aad\0";

/// Split a v2 segment file into (AAD = profile ‖ len ‖ header, nonce ‖ ct).
fn split_segment(file: &[u8]) -> (Vec<u8>, Vec<u8>) {
    assert!(file.starts_with(PROFILE));
    let p = PROFILE.len();
    let len = u32::from_be_bytes(file[p..p + 4].try_into().unwrap()) as usize;
    let end = p + 4 + len;
    (file[..end].to_vec(), file[end..].to_vec())
}

async fn seal(w: &Wire, h: &Value, pt: &[u8], aad: &[u8]) -> (Value, Vec<u8>) {
    let mut out = Vec::new();
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": pt.len()});
    let (head, end) = w.streamed("secrets.seal", args, feed_bytes(pt.to_vec()), |b| out.extend_from_slice(b)).await.unwrap();
    assert_eq!(end, None, "seal stream closed normally");
    assert_eq!(head["streamed"], true);
    assert_eq!(head["sealed_length"].as_u64(), Some(out.len() as u64));
    (head, out)
}

async fn unseal(w: &Wire, h: &Value, sealed: Vec<u8>, aad: &[u8]) -> Result<Vec<u8>, ozma_capability::fault::FaultError> {
    let mut out = Vec::new();
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": sealed.len()});
    let (head, end) = w.streamed("secrets.unseal", args, feed_bytes(sealed), |b| out.extend_from_slice(b)).await?;
    assert_eq!(end, None, "unseal stream closed normally");
    assert_eq!(head, json!({"streamed": true, "plaintext_length": out.len()}));
    Ok(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_seal_over_the_wire_and_python_v2_segments() {
    let w = wire(true).await;
    let footage = w.call("secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
    let creds = w.call("secrets.open", json!({"lease": "creds", "operations": ["seal", "unseal"]})).await.unwrap();
    assert_eq!(footage["algorithm"], "chacha20-poly1305");
    let mut report = Map::new();

    // ── Sizes, both profiles, over the wire ──────────────────────────────
    let mut sizes = Vec::new();
    for (profile, h) in [("camera", &footage), ("policy", &creds)] {
        for n in [0usize, 1, 16 * 1024, 16 * 1024 + 1, 200 * 1024, 5 * 1024 * 1024] {
            let pt = payload(n);
            let aad = b"org.ozma.controller.cameras/c42";
            let t = std::time::Instant::now();
            let (head, sealed) = seal(&w, h, &pt, aad).await;
            let back = unseal(&w, h, sealed.clone(), aad).await.unwrap();
            assert_eq!(back, pt, "{profile} {n}");
            let mut single = Value::Null;
            if n <= 16 * 1024 {
                let s = if profile == "camera" { B64.encode(&sealed) } else { String::from_utf8(sealed.clone()).unwrap() };
                let v = w.call("secrets.unseal", json!({"handle": h["handle"], "sealed": s, "aad_b64": B64.encode(aad)})).await.unwrap();
                assert_eq!(B64.decode(v["plaintext_b64"].as_str().unwrap()).unwrap(), pt, "single-shot opens streamed ({profile} {n})");
                single = json!("opens");
            }
            sizes.push(json!({"profile": profile, "plaintext": n, "sealed_length": sealed.len(), "sealed_format": head["sealed_format"],
                              "round_trip": "ok", "single_shot_unseal": single, "ms": t.elapsed().as_millis() as u64}));
        }
    }
    report.insert("sizes".into(), Value::Array(sizes));

    // ── Fail closed over the wire ────────────────────────────────────────
    let pt = payload(200 * 1024);
    let aad = b"c42-fail-closed".as_slice();
    let (_, sealed) = seal(&w, &footage, &pt, aad).await;
    let frames: Vec<Vec<u8>> = sealed.chunks(FRAME).map(<[u8]>::to_vec).collect();
    let mut reordered = frames.clone();
    reordered.swap(1, 4);
    let mut tampered = sealed.clone();
    tampered[100_000] ^= 0x40;
    let cases: Vec<(&str, Vec<Vec<u8>>, usize)> = vec![
        ("truncated (early close)", frames[..3].to_vec(), sealed.len()),
        ("truncated (consistent length)", frames[..3].to_vec(), 3 * FRAME),
        ("reordered", reordered, sealed.len()),
        ("tampered mid-way", tampered.chunks(FRAME).map(<[u8]>::to_vec).collect(), sealed.len()),
    ];
    let mut fails = Vec::new();
    for (name, fr, declared) in cases {
        let mut got = 0usize;
        let args = json!({"handle": footage["handle"], "aad_b64": B64.encode(aad), "content_length": declared});
        let r = w.streamed("secrets.unseal", args, feed_frames(fr), |b| got += b.len()).await;
        let e = r.err().unwrap_or_else(|| panic!("{name}: answered"));
        assert_eq!(e.fault, Fault::InvalidRequest, "{name}");
        assert_eq!(got, 0, "{name}: no plaintext frame");
        fails.push(json!({"case": name, "fault": "invalid_request", "plaintext_bytes_released": got}));
    }
    assert_eq!(unseal(&w, &footage, sealed, aad).await.unwrap(), pt, "the intact stream opens");
    report.insert("fail_closed_wire".into(), Value::Array(fails));

    // ── Python v2 segments ───────────────────────────────────────────────
    match python() {
        None => {
            eprintln!("C4.2: python3 with cryptography not found; Python interop skipped");
            report.insert("python".into(), json!("skipped"));
        }
        Some(py) => {
            let d = w.dir.path();
            let out = segment_py(&w, &py, &["key-id"]);
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), footage["key_id"].as_str().unwrap(), "same footage key in Python and Rust");
            std::fs::write(d.join("identity.json"), json!({"policy_id": "pol-c42", "segment_id": "seg-000123", "recorded_at": 1_765_800_000}).to_string()).unwrap();
            let path = |n: &str| d.join(n).to_string_lossy().to_string();
            let mut py_report = Map::new();
            for (label, n) in [("200KiB", 200 * 1024usize), ("3MiB", 3 * 1024 * 1024 + 5)] {
                let plain = payload(n);
                std::fs::write(d.join("plain"), &plain).unwrap();
                // Python seals → Rust unseals streamed.
                let o = segment_py(&w, &py, &["encrypt", &path("identity.json"), &path("plain"), &path("py.enc")]);
                assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
                let file = std::fs::read(d.join("py.enc")).unwrap();
                let (seg_aad, body) = split_segment(&file);
                let back = unseal(&w, &footage, body.clone(), &seg_aad).await.unwrap();
                assert_eq!(back, plain, "Python v2 segment opens streamed in Rust ({label})");
                // A tampered Python segment does not.
                let mut bad = body.clone();
                let mid = bad.len() / 2;
                bad[mid] ^= 1;
                assert_eq!(unseal(&w, &footage, bad, &seg_aad).await.unwrap_err().fault, Fault::InvalidRequest);
                // Another identity (AAD) does not.
                let mut other_aad = seg_aad.clone();
                *other_aad.last_mut().unwrap() ^= 1;
                assert!(unseal(&w, &footage, body, &other_aad).await.is_err());
                // Rust seals streamed → Python decrypts.
                let (_, sealed) = seal(&w, &footage, &plain, &seg_aad).await;
                let rust_file = [seg_aad.as_slice(), &sealed].concat();
                std::fs::write(d.join("rust.enc"), &rust_file).unwrap();
                let o = segment_py(&w, &py, &["decrypt", &path("identity.json"), &path("rust.enc"), &path("rust.dec")]);
                assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
                assert_eq!(std::fs::read(d.join("rust.dec")).unwrap(), plain, "Python opens the Rust streamed segment ({label})");
                // Deterministic given the nonce: Python with Rust's nonce
                // writes the same file, byte for byte.
                let nonce_hex: String = sealed[..12].iter().map(|b| format!("{b:02x}")).collect();
                let o = segment_py(&w, &py, &["encrypt", &path("identity.json"), &path("plain"), &path("py-fixed.enc"), &nonce_hex]);
                assert!(o.status.success());
                let identical = std::fs::read(d.join("py-fixed.enc")).unwrap() == rust_file;
                assert!(identical, "byte-identical v2 segment ({label})");
                // Python refuses a tampered Rust segment.
                let mut bad = rust_file.clone();
                let mid = seg_aad.len() + 12 + n / 2;
                bad[mid] ^= 1;
                std::fs::write(d.join("bad.enc"), &bad).unwrap();
                let o = segment_py(&w, &py, &["decrypt", &path("identity.json"), &path("bad.enc"), &path("bad.dec")]);
                assert_eq!(o.status.code(), Some(3), "Python fails closed on a tampered Rust segment");
                py_report.insert(label.into(), json!({
                    "plaintext": n, "file": file.len(), "python_seal_rust_streamed_unseal": "ok",
                    "rust_streamed_seal_python_decrypt": "ok", "byte_identical_with_same_nonce": identical,
                    "tampered_python_segment_rust": "invalid_request", "tampered_rust_segment_python": String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or_default().to_string(),
                }));
            }
            report.insert("python".into(), Value::Object(py_report));
        }
    }

    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("c42");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("wire.json"), serde_json::to_vec_pretty(&Value::Object(report)).unwrap()).unwrap();
}
