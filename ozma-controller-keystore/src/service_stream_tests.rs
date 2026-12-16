// SPDX-License-Identifier: AGPL-3.0-only
//! Streamed `secrets.seal` / `secrets.unseal` (C4.2) at the service: the
//! envelope equals the single-shot one for both profiles, single-shot and
//! streamed values open each other, and every bad body fails closed with no
//! plaintext frame.

use super::tests::{call, fx, Fx};
use super::*;
use bytes::Bytes;
use ozma_capability::context::Caller;
use ozma_capability::session::{Ack, Chunk};

const CAMERA_AAD: &[u8] = b"ozma:camera-segment:v2:chacha20poly1305:aad\0\0\0\0\x05hdr{}";

/// A request body: `frames`, then `end` (`Some(None)` a complete close,
/// `Some(Some(code))` an abort, `None` the stream just ends).
fn body(frames: Vec<Vec<u8>>, end: Option<Option<u16>>) -> ChunkStream {
    let (tx, stream) = ChunkStream::channel(8);
    tokio::spawn(async move {
        for f in frames {
            if tx.send((Chunk::Data(Bytes::from(f)), Ack::new(|| {}))).await.is_err() {
                return;
            }
        }
        if let Some(code) = end {
            let _ = tx.send((Chunk::Close(code), Ack::new(|| {}))).await;
        }
    });
    stream
}

fn frames(data: &[u8], piece: usize) -> Vec<Vec<u8>> {
    data.chunks(piece.max(1)).map(<[u8]>::to_vec).collect()
}

async fn streamed(svc: &KeystoreService, method: &str, args: Value, b: ChunkStream, response_stream: bool) -> Result<CoreReply, FaultError> {
    svc.call_streamed(
        CoreCall {
            caller: Caller { capability: "cameras".into(), generation: 1 },
            contract: CORE_CONTRACT.into(),
            major: 1,
            method: method.into(),
            args: args.as_object().unwrap().clone(),
            delegated: None,
            timeout_ms: 30_000,
        },
        Some(b),
        response_stream,
    )
    .await
}

/// The head, the body bytes and how the body ended (`None` = `close`).
async fn collect(r: CoreReply) -> (Value, Vec<u8>, Option<u16>) {
    let CoreReply::Streamed { result, mut body } = r else { panic!("not streamed") };
    let mut out = Vec::new();
    loop {
        match body.recv().await {
            Some(Chunk::Data(b)) => out.extend_from_slice(&b),
            Some(Chunk::Close(code)) => return (result, out, code),
            other => panic!("{other:?}"),
        }
    }
}

async fn seal_s(svc: &KeystoreService, h: &Value, pt: &[u8], aad: &[u8]) -> (Value, Vec<u8>) {
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": pt.len()});
    let (head, bytes, end) = collect(streamed(svc, "secrets.seal", args, body(frames(pt, 32 * 1024), Some(None)), true).await.unwrap()).await;
    assert_eq!(end, None, "complete close");
    assert_eq!(head["sealed_length"].as_u64(), Some(bytes.len() as u64));
    (head, bytes)
}

async fn unseal_s(svc: &KeystoreService, h: &Value, sealed: &[u8], aad: &[u8], piece: usize) -> Result<Vec<u8>, FaultError> {
    let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": sealed.len()});
    let r = streamed(svc, "secrets.unseal", args, body(frames(sealed, piece), Some(None)), true).await?;
    let (head, bytes, end) = collect(r).await;
    assert_eq!(end, None);
    assert_eq!(head, json!({"streamed": true, "plaintext_length": bytes.len()}));
    Ok(bytes)
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

/// The single-shot `sealed` string of streamed sealed bytes.
fn as_single_shot(camera: bool, bytes: &[u8]) -> String {
    if camera {
        B64.encode(bytes)
    } else {
        String::from_utf8(bytes.to_vec()).unwrap()
    }
}

struct Handles {
    footage: Value,
    creds: Value,
}

async fn handles(f: &Fx) -> Handles {
    let s = &f.svc;
    let footage = call(s, "cameras", 1, "secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
    let creds = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal", "unseal"]})).await.unwrap();
    Handles { footage, creds }
}

#[tokio::test]
async fn streamed_envelope_is_the_single_shot_envelope() {
    let f = fx();
    let s = &f.svc;
    let hs = handles(&f).await;
    let footage_key = s.store().secret_key("cameras.footage", "footage").unwrap();
    let creds_key = s.store().secret_key("cameras.recording-backends", "").unwrap();
    let sizes = [0usize, 1, MAX_SEAL_BYTES, MAX_SEAL_BYTES + 1, 200 * 1024, 3 * 1024 * 1024 + 7];
    for (camera, h) in [(true, &hs.footage), (false, &hs.creds)] {
        let aad: &[u8] = if camera { CAMERA_AAD } else { b"org.ozma.controller.cameras/segment/1/body" };
        for &n in &sizes {
            let pt = payload(n);
            let (head, bytes) = seal_s(s, h, &pt, aad).await;
            assert_eq!(head["algorithm"], h["algorithm"], "{n}");
            assert_eq!(head["key_id"], h["key_id"]);
            assert_eq!(head["sealed_format"], if camera { "nonce-ct" } else { "json-v1" });
            // Byte-identical to the one-shot AEAD with the same nonce (the
            // only random input).
            if camera {
                use chacha20poly1305::aead::{Aead, KeyInit, Payload};
                let c = chacha20poly1305::ChaCha20Poly1305::new_from_slice(footage_key.key_bytes()).unwrap();
                let want = c.encrypt(chacha20poly1305::Nonce::from_slice(&bytes[..12]), Payload { msg: &pt, aad }).unwrap();
                assert_eq!(&bytes[12..], &want[..], "camera {n}");
            } else {
                let v: Value = serde_json::from_slice(&bytes).unwrap();
                let nonce = B64.decode(v["nonce"].as_str().unwrap()).unwrap();
                let a = crate::secrets::seal_algorithm();
                let ct = crate::secrets::providers().seal(a, creds_key.key_bytes(), &nonce, &creds_key.aad(a.as_str(), aad), &pt).unwrap();
                let want = json!({"v": 1, "alg": a.as_str(), "kid": creds_key.key_id, "nonce": B64.encode(&nonce), "ct": B64.encode(ct)}).to_string();
                assert_eq!(bytes, want.as_bytes(), "policy {n}");
            }
            // Streamed opens streamed, in any framing.
            for piece in [1usize, 4093, 32 * 1024] {
                if n > 64 * 1024 && piece < 1024 {
                    continue;
                }
                assert_eq!(unseal_s(s, h, &bytes, aad, piece).await.unwrap(), pt, "{camera} {n} {piece}");
            }
            // Single-shot opens streamed, and streamed opens single-shot.
            if n <= MAX_SEAL_BYTES {
                let back = call(s, "cameras", 1, "secrets.unseal", json!({"handle": h["handle"], "sealed": as_single_shot(camera, &bytes), "aad_b64": B64.encode(aad)})).await.unwrap();
                assert_eq!(B64.decode(back["plaintext_b64"].as_str().unwrap()).unwrap(), pt);
                let single = call(s, "cameras", 1, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": B64.encode(&pt), "aad_b64": B64.encode(aad)})).await.unwrap();
                let raw = single["sealed"].as_str().unwrap();
                let raw = if camera { B64.decode(raw).unwrap() } else { raw.as_bytes().to_vec() };
                assert_eq!(unseal_s(s, h, &raw, aad, 1000).await.unwrap(), pt);
            } else {
                let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": B64.encode(&pt)})).await.unwrap_err();
                assert_eq!(e.fault, Fault::ResourceExhausted, "the single-shot limit is unchanged");
            }
        }
    }
    assert_eq!(s.streams_in_progress(), 0, "every stream released its spool");
}

/// A streamed body on a call without `response_stream` answers inline up
/// to the single-shot limit, `resource_exhausted` past it.
#[tokio::test]
async fn streamed_body_with_an_inline_answer() {
    let f = fx();
    let s = &f.svc;
    let hs = handles(&f).await;
    for h in [&hs.footage, &hs.creds] {
        let pt = payload(MAX_SEAL_BYTES);
        let r = streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": pt.len()}), body(frames(&pt, 5000), Some(None)), false).await.unwrap();
        let CoreReply::Value(v) = r else { panic!("inline") };
        let back = call(s, "cameras", 1, "secrets.unseal", json!({"handle": h["handle"], "sealed": v["sealed"]})).await.unwrap();
        assert_eq!(B64.decode(back["plaintext_b64"].as_str().unwrap()).unwrap(), pt);
        let raw = v["sealed"].as_str().unwrap();
        let raw = if h["algorithm"] == "chacha20-poly1305" { B64.decode(raw).unwrap() } else { raw.as_bytes().to_vec() };
        let r = streamed(s, "secrets.unseal", json!({"handle": h["handle"], "content_length": raw.len()}), body(frames(&raw, 999), Some(None)), false).await.unwrap();
        let CoreReply::Value(v) = r else { panic!("inline") };
        assert_eq!(B64.decode(v["plaintext_b64"].as_str().unwrap()).unwrap(), pt);
        let big = payload(MAX_SEAL_BYTES + 1);
        let e = streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": big.len()}), body(frames(&big, 5000), Some(None)), false).await.err().unwrap();
        assert_eq!(e.fault, Fault::ResourceExhausted);
    }
}

/// (name, body frames, how the body ends, declared length, AAD).
type BadCase = (&'static str, Vec<Vec<u8>>, Option<Option<u16>>, u64, Vec<u8>);

/// Truncated, reordered, tampered, aborted, extended and relabelled
/// bodies: each is a fault, never a streamed answer, so no plaintext frame
/// is produced.
#[tokio::test]
async fn bad_streams_fail_closed() {
    let f = fx();
    let s = &f.svc;
    let hs = handles(&f).await;
    let pt = payload(200 * 1024);
    for (camera, h) in [(true, &hs.footage), (false, &hs.creds)] {
        let aad = if camera { CAMERA_AAD } else { b"ctx".as_slice() };
        let (_, sealed) = seal_s(s, h, &pt, aad).await;
        let piece = 32 * 1024;
        let fr = frames(&sealed, piece);
        let mut cases: Vec<BadCase> = Vec::new();
        let n = sealed.len() as u64;
        // Truncated: declared length, early close.
        cases.push(("truncated, early close", fr[..3].to_vec(), Some(None), n, aad.to_vec()));
        // Truncated consistently (declared = sent): the tag fails.
        let cut: Vec<u8> = fr[..3].concat();
        cases.push(("truncated, consistent length", frames(&cut, piece), Some(None), cut.len() as u64, aad.to_vec()));
        // Truncated by one byte at the end (the tag).
        cases.push(("last byte missing", frames(&sealed[..sealed.len() - 1], piece), Some(None), n - 1, aad.to_vec()));
        // Reordered frames.
        let mut re = fr.clone();
        re.swap(2, 3);
        cases.push(("reordered", re, Some(None), n, aad.to_vec()));
        // Tampered mid-way (a ciphertext byte, a base64 digit for JSON).
        let mut t = sealed.clone();
        let mid = t.len() / 2;
        t[mid] = if camera { t[mid] ^ 1 } else if t[mid] == b'A' { b'B' } else { b'A' };
        cases.push(("tampered mid-way", frames(&t, piece), Some(None), n, aad.to_vec()));
        // Tampered tag.
        let mut t = sealed.clone();
        let at = if camera { t.len() - 1 } else { t.iter().rposition(|c| *c == b'"').unwrap() - 8 };
        t[at] = if t[at] == b'A' { b'B' } else { b'A' };
        cases.push(("tampered tag", frames(&t, piece), Some(None), n, aad.to_vec()));
        // Aborted by the caller mid-way, lost without close.
        cases.push(("aborted 1011", fr[..3].to_vec(), Some(Some(1011)), n, aad.to_vec()));
        cases.push(("ended without close", fr[..3].to_vec(), None, n, aad.to_vec()));
        // Longer than declared; trailing data.
        cases.push(("longer than declared", fr.clone(), Some(None), n - 10, aad.to_vec()));
        let mut extra = sealed.clone();
        extra.extend_from_slice(b"xx");
        cases.push(("trailing data", frames(&extra, piece), Some(None), n + 2, aad.to_vec()));
        // Another AAD.
        cases.push(("wrong aad", fr.clone(), Some(None), n, b"other".to_vec()));
        for (name, frames, end, declared, aad) in cases {
            let args = json!({"handle": h["handle"], "aad_b64": B64.encode(&aad), "content_length": declared});
            let r = streamed(s, "secrets.unseal", args, body(frames, end), true).await;
            let e = r.err().unwrap_or_else(|| panic!("{name} ({camera}): answered"));
            assert!(matches!(e.fault, Fault::InvalidRequest | Fault::Uncertain), "{name}: {e:?}");
        }
        // The intact stream still opens (the handle is fine).
        assert_eq!(unseal_s(s, h, &sealed, aad, piece).await.unwrap(), pt);
        // A seal whose body is aborted answers a fault, no envelope.
        let args = json!({"handle": h["handle"], "content_length": pt.len()});
        let e = streamed(s, "secrets.seal", args.clone(), body(frames(&pt[..100_000], piece), Some(Some(1011))), true).await.err().unwrap();
        assert_eq!(e.fault, Fault::InvalidRequest);
        let e = streamed(s, "secrets.seal", args, body(frames(&pt[..100_000], piece), Some(None)), true).await.err().unwrap();
        assert_eq!(e.fault, Fault::InvalidRequest, "seal truncated");
    }
    // Another secret's handle does not open the camera stream.
    let (_, sealed) = seal_s(s, &hs.footage, &pt, CAMERA_AAD).await;
    let r = unseal_s(s, &hs.creds, &sealed, CAMERA_AAD, 32 * 1024).await;
    assert_eq!(r.unwrap_err().fault, Fault::InvalidRequest);
    assert_eq!(s.streams_in_progress(), 0);
}

/// Arguments, handles and limits of the streamed forms.
#[tokio::test]
async fn streamed_arguments_handles_and_limits() {
    let f = fx();
    let s = &f.svc;
    let hs = handles(&f).await;
    let h = &hs.footage;
    let e = |r: Result<CoreReply, FaultError>| r.err().map(|e| e.fault);
    let empty = || body(vec![], Some(None));
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": h["handle"]}), empty(), true).await), Some(Fault::InvalidRequest), "content_length required");
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": 0, "plaintext_b64": ""}), empty(), true).await), Some(Fault::InvalidRequest), "plaintext_b64 and a body");
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": MAX_STREAM_BYTES + 1}), empty(), true).await), Some(Fault::ResourceExhausted));
    assert_eq!(e(streamed(s, "secrets.unseal", json!({"handle": h["handle"], "content_length": MAX_STREAM_SEALED_BYTES + 1}), empty(), true).await), Some(Fault::ResourceExhausted));
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": 3, "usage": "mac-key"}), body(vec![b"key".to_vec()], Some(None)), true).await), Some(Fault::InvalidRequest), "MAC keys are inline");
    assert_eq!(e(streamed(s, "secrets.mac", json!({"handle": h["handle"]}), empty(), true).await), Some(Fault::Unsupported));
    // A seal-only handle cannot unseal streamed; a foreign one is unknown.
    let so = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
    assert_eq!(e(streamed(s, "secrets.unseal", json!({"handle": so["handle"], "content_length": 0}), empty(), true).await), Some(Fault::Denied));
    let other = call(s, "mesh-connect", 1, "secrets.open", json!({"lease": "wg-keys", "operations": ["seal"]})).await.unwrap();
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": other["handle"], "content_length": 0}), empty(), true).await), Some(Fault::NotFound));
    // A handle closed while its body is in flight: no answer.
    let tmp = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
    let (tx, b) = ChunkStream::channel(8);
    let args = json!({"handle": tmp["handle"], "content_length": 4});
    let pending = streamed(s, "secrets.seal", args, b, true);
    let closer = async {
        tx.send((Chunk::Data(Bytes::from_static(b"ab")), Ack::new(|| {}))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        call(s, "cameras", 1, "secrets.close", json!({"handle": tmp["handle"]})).await.unwrap();
        tx.send((Chunk::Data(Bytes::from_static(b"cd")), Ack::new(|| {}))).await.unwrap();
        tx.send((Chunk::Close(None), Ack::new(|| {}))).await.unwrap();
    };
    let (r, ()) = tokio::join!(pending, closer);
    assert_eq!(e(r), Some(Fault::NotFound), "closed mid-stream");
    // At most MAX_CONCURRENT_STREAMS at once.
    let mut open = Vec::new();
    let mut senders = Vec::new();
    for _ in 0..crate::stream::MAX_CONCURRENT_STREAMS {
        let (tx, b) = ChunkStream::channel(8);
        senders.push(tx);
        open.push(Box::pin(streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": 1}), b, true)));
    }
    for fut in open.iter_mut() {
        assert!(futures_poll_once(fut.as_mut()).await.is_none());
    }
    assert_eq!(s.streams_in_progress(), crate::stream::MAX_CONCURRENT_STREAMS);
    assert_eq!(e(streamed(s, "secrets.seal", json!({"handle": h["handle"], "content_length": 1}), empty(), true).await), Some(Fault::ResourceExhausted));
    drop(senders);
    for fut in open {
        assert!(fut.await.is_err(), "ended without close");
    }
    assert_eq!(s.streams_in_progress(), 0);
}

/// Poll a future once (it must be waiting on its body).
async fn futures_poll_once<F: std::future::Future + Unpin>(mut f: F) -> Option<F::Output> {
    let mut f = std::pin::Pin::new(&mut f);
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        std::task::Poll::Ready(v) => std::task::Poll::Ready(Some(v)),
        std::task::Poll::Pending => std::task::Poll::Ready(None),
    })
    .await
}

/// Every streamed head and body, checked for any encoding of the keys
/// (the root, both secret keys, the key_store.py master), and the spool
/// directory holds no named file.
#[tokio::test]
async fn streamed_answers_carry_no_key_material() {
    let f = fx();
    let s = &f.svc;
    let hs = handles(&f).await;
    let mut text = String::new();
    let mut raw = Vec::new();
    for (h, aad) in [(&hs.footage, CAMERA_AAD), (&hs.creds, b"x".as_slice())] {
        let pt = payload(100_000);
        let (head, sealed) = seal_s(s, h, &pt, aad).await;
        text.push_str(&head.to_string());
        raw.extend_from_slice(&sealed);
        let args = json!({"handle": h["handle"], "aad_b64": B64.encode(aad), "content_length": sealed.len()});
        let (head, back, _) = collect(streamed(s, "secrets.unseal", args, body(frames(&sealed, 32 * 1024), Some(None)), true).await.unwrap()).await;
        text.push_str(&head.to_string());
        assert_eq!(back, pt);
    }
    let store = s.store();
    let keys: Vec<Vec<u8>> = vec![
        store.root().unwrap().key_bytes().to_vec(),
        store.secret_key("cameras.recording-backends", "").unwrap().key_bytes().to_vec(),
        store.secret_key("cameras.footage", "footage").unwrap().key_bytes().to_vec(),
        f.paths.load_master_key(false).unwrap().material().to_vec(),
    ];
    let raw_text = String::from_utf8_lossy(&raw).to_string();
    for k in &keys {
        for form in [crate::fsio::hex(k), B64.encode(k)] {
            assert!(!text.contains(&form) && !raw_text.contains(&form), "an answer contains key material");
        }
        for w in k.windows(8) {
            assert!(!raw.windows(8).any(|r| r == w), "raw key bytes in a stream");
            assert!(!text.contains(&crate::fsio::hex(w)));
        }
    }
    // The spool directory exists (0700) and has no named entries: spools
    // are unnamed files, gone with their stream.
    let dir = &s.spool_dir;
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    // No method of the key store exports a key: the method set is fixed and
    // an export-shaped call is unsupported, inline or streamed.
    assert_eq!(METHODS.len(), 12);
    for m in ["secrets.export", "secrets.key", "secrets.read", "secrets.seal_stream"] {
        assert_eq!(call(s, "cameras", 1, m, json!({"handle": hs.footage["handle"]})).await.unwrap_err().fault, Fault::Unsupported);
        let r = streamed(s, m, json!({"handle": hs.footage["handle"]}), body(vec![], Some(None)), true).await;
        assert_eq!(r.err().unwrap().fault, Fault::Unsupported);
    }
}
