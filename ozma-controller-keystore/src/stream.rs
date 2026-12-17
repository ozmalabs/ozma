// SPDX-License-Identifier: AGPL-3.0-only
//! Streamed `secrets.seal` / `secrets.unseal` (C4.2, proposed contract
//! delta C42-STREAMED-SEAL).
//!
//! A payload over the 16 KiB single-shot limit travels as an ABI 1.1
//! streamed rpc: the request body as `stream` data frames (`streamed:
//! true`), the answer `{streamed: true, ...}` followed by data frames
//! (`response_stream: true`). The envelope is the single-shot one, byte for
//! byte: one AEAD message over the whole payload with one nonce, computed
//! incrementally ([`StreamAead`]: ChaCha20 or XChaCha20 keystream and
//! Poly1305 over `aad ‖ pad ‖ ct ‖ pad ‖ len(aad) ‖ len(ct)`, RFC 8439 and
//! draft-irtf-cfrg-xchacha). There is no chunked format, so a ciphertext
//! sealed streamed opens single-shot (when it fits) and the reverse.
//!
//! The ABI ends a request body once its call is answered (revision 5,
//! *Ending a body after an early answer*), so the core cannot answer while
//! the body is still arriving. Both directions therefore go through a
//! **spool**: an unnamed temporary file (`O_TMPFILE`, mode 0600, in
//! `<state>/keystore-spool`) that only ever holds **ciphertext**. Seal
//! encrypts each frame as it arrives and spools the ciphertext; after the
//! body's `close` it answers and streams the envelope from the spool.
//! Unseal spools the ciphertext, then verifies the Poly1305 tag over the
//! whole spool and only then answers and streams plaintext, decrypting from
//! the spool (and recomputing the tag on the way, so a spool changed under
//! the core ends the stream with close 1011). A truncated, reordered or
//! tampered body is a fault before any plaintext frame exists. Memory per
//! call is a few frames; disk is the payload size, bounded by
//! [`MAX_STREAM_BYTES`] and [`MAX_CONCURRENT_STREAMS`].
//!
//! Key bytes stay in [`crate::secrets::SecretKey`]: it builds the
//! [`StreamAead`] (keystream and MAC state only) and is dropped before the
//! answer is streamed.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::session::{Ack, Chunk, ChunkStream};
use poly1305::universal_hash::{KeyInit, UniversalHash};
use poly1305::Poly1305;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::error::KeyError;

/// Largest plaintext one streamed seal takes (1 GiB).
pub const MAX_STREAM_BYTES: u64 = 1 << 30;
/// Largest streamed body of an unseal: the JSON form of the largest
/// plaintext (base64 of ct and tag, plus the envelope's other members).
pub const MAX_STREAM_SEALED_BYTES: u64 = (MAX_STREAM_BYTES + 16).div_ceil(3) * 4 + 4096;
/// Streamed seals and unseals in progress at once (each holds a spool).
pub const MAX_CONCURRENT_STREAMS: usize = 8;
/// Bytes per answer data frame (a multiple of 3, so base64 output frames
/// stay whole; under the 64 KiB wire frame once base64-encoded).
pub const FRAME_BYTES: usize = 24 * 1024;
/// Window of the answer's chunk channel.
const WINDOW: usize = 8;
/// Largest envelope text outside `ct` in the JSON form.
pub const MAX_JSON_MEMBERS: usize = 4096;
const TAG: usize = 16;
const BLOCK: u64 = 64;

/// The two streamable AEADs: the policy's `xchacha20-poly1305` and the
/// camera profile's `chacha20-poly1305`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAlg {
    ChaCha20Poly1305,
    XChaCha20Poly1305,
}

impl StreamAlg {
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "chacha20-poly1305" => Some(Self::ChaCha20Poly1305),
            "xchacha20-poly1305" => Some(Self::XChaCha20Poly1305),
            _ => None,
        }
    }

    pub fn nonce_len(self) -> usize {
        match self {
            Self::ChaCha20Poly1305 => 12,
            Self::XChaCha20Poly1305 => 24,
        }
    }
}

enum Keystream {
    C(chacha20::ChaCha20),
    X(chacha20::XChaCha20),
}

impl Keystream {
    fn apply(&mut self, b: &mut [u8]) {
        match self {
            Keystream::C(c) => c.apply_keystream(b),
            Keystream::X(c) => c.apply_keystream(b),
        }
    }

    fn seek(&mut self, pos: u64) {
        match self {
            Keystream::C(c) => c.seek(pos),
            Keystream::X(c) => c.seek(pos),
        }
    }
}

/// One (X)ChaCha20-Poly1305 message computed incrementally; the same bytes
/// as the one-shot AEAD for the same key, nonce, aad and plaintext.
pub(crate) struct StreamAead {
    ks: Keystream,
    mac: Poly1305,
    partial: [u8; 16],
    partial_len: usize,
    aad_len: u64,
    ct_len: u64,
}

impl StreamAead {
    /// Only [`crate::secrets::SecretKey`] calls this (the key stays there).
    pub(crate) fn new(alg: StreamAlg, key: &[u8], nonce: &[u8], aad: &[u8]) -> Result<Self, KeyError> {
        if key.len() != 32 || nonce.len() != alg.nonce_len() {
            return Err(KeyError::Invalid("stream cipher key or nonce length".into()));
        }
        let mut ks = match alg {
            StreamAlg::ChaCha20Poly1305 => Keystream::C(chacha20::ChaCha20::new(key.into(), nonce.into())),
            StreamAlg::XChaCha20Poly1305 => Keystream::X(chacha20::XChaCha20::new(key.into(), nonce.into())),
        };
        let mut mac_key = [0u8; 32];
        ks.apply(&mut mac_key);
        let mut mac = Poly1305::new((&mac_key).into());
        mac_key.zeroize();
        ks.seek(BLOCK);
        mac.update_padded(aad);
        Ok(Self { ks, mac, partial: [0; 16], partial_len: 0, aad_len: aad.len() as u64, ct_len: 0 })
    }

    /// Feed ciphertext to the MAC (any chunking).
    pub(crate) fn mac_ct(&mut self, mut ct: &[u8]) {
        self.ct_len += ct.len() as u64;
        if self.partial_len > 0 {
            let n = (16 - self.partial_len).min(ct.len());
            self.partial[self.partial_len..self.partial_len + n].copy_from_slice(&ct[..n]);
            self.partial_len += n;
            ct = &ct[n..];
            if self.partial_len < 16 {
                return;
            }
            self.mac.update(&[self.partial.into()]);
            self.partial_len = 0;
        }
        let (whole, rest) = ct.as_chunks::<16>();
        if !whole.is_empty() {
            let blocks: Vec<poly1305::Block> = whole.iter().map(|c| poly1305::Block::from(*c)).collect();
            self.mac.update(&blocks);
        }
        self.partial[..rest.len()].copy_from_slice(rest);
        self.partial_len = rest.len();
    }

    /// Encrypt in place and authenticate.
    pub(crate) fn encrypt(&mut self, buf: &mut [u8]) {
        self.ks.apply(buf);
        self.mac_ct(buf);
    }

    /// Authenticate, then decrypt in place (the caller has verified the
    /// whole message's tag before releasing anything).
    pub(crate) fn decrypt(&mut self, buf: &mut [u8]) {
        self.mac_ct(buf);
        self.ks.apply(buf);
    }

    pub(crate) fn tag(mut self) -> [u8; TAG] {
        if self.partial_len > 0 {
            self.mac.update_padded(&self.partial[..self.partial_len]);
        }
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&self.aad_len.to_le_bytes());
        lens[8..].copy_from_slice(&self.ct_len.to_le_bytes());
        self.mac.update(&[lens.into()]);
        self.partial.zeroize();
        self.mac.finalize().into()
    }
}

/// How the sealed bytes of a profile are laid out on the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealedFormat {
    /// Camera profile (CAM-SEGMENT-SEAL): `nonce ‖ ct ‖ tag`, raw. The
    /// single-shot `sealed` is its standard base64.
    NonceCt,
    /// Policy profile: the exact text of the single-shot `sealed` JSON;
    /// `prefix` ends with `"ct":"`, `suffix` starts with its closing quote.
    JsonV1 { prefix: String, suffix: String },
}

impl SealedFormat {
    pub fn name(&self) -> &'static str {
        match self {
            SealedFormat::NonceCt => "nonce-ct",
            SealedFormat::JsonV1 { .. } => "json-v1",
        }
    }
}

/// Counts streams in progress; a [`StreamSlot`] frees its place on drop.
#[derive(Debug, Default)]
pub struct StreamLimiter(Arc<AtomicUsize>);

pub struct StreamSlot(Arc<AtomicUsize>);

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl StreamLimiter {
    pub fn acquire(&self) -> Result<StreamSlot, FaultError> {
        let n = self.0.fetch_add(1, Ordering::AcqRel);
        let slot = StreamSlot(self.0.clone());
        if n >= MAX_CONCURRENT_STREAMS {
            return Err(FaultError::new(Fault::ResourceExhausted, format!("more than {MAX_CONCURRENT_STREAMS} streamed seals in progress")));
        }
        Ok(slot)
    }

    pub fn in_progress(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }
}

fn bad(m: impl Into<String>) -> FaultError {
    FaultError::new(Fault::InvalidRequest, m)
}

fn spool_fault(e: std::io::Error) -> FaultError {
    if e.raw_os_error() == Some(libc::ENOSPC) {
        FaultError::new(Fault::ResourceExhausted, "no space for the stream spool")
    } else {
        FaultError::new(Fault::Unavailable, format!("stream spool: {e}"))
    }
}

/// The ciphertext spool: an unnamed 0600 file in the spool directory.
pub struct Spool {
    file: std::fs::File,
    len: u64,
}

impl Spool {
    pub fn create(dir: &Path) -> Result<Self, FaultError> {
        if !dir.exists() {
            std::fs::create_dir_all(dir).map_err(spool_fault)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(spool_fault)?;
        }
        let file = tempfile::tempfile_in(dir).map_err(spool_fault)?;
        Ok(Self { file, len: 0 })
    }

    pub fn write(&mut self, b: &[u8]) -> Result<(), FaultError> {
        self.file.write_all(b).map_err(spool_fault)?;
        self.len += b.len() as u64;
        Ok(())
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Read `[from, to)` in pieces of at most `piece` bytes.
    pub fn for_each(&mut self, from: u64, to: u64, piece: usize, mut f: impl FnMut(&mut [u8]) -> Result<(), FaultError>) -> Result<(), FaultError> {
        self.file.seek(SeekFrom::Start(from)).map_err(spool_fault)?;
        let mut buf = vec![0u8; piece];
        let mut left = to - from;
        while left > 0 {
            let n = (left as usize).min(piece);
            self.file.read_exact(&mut buf[..n]).map_err(spool_fault)?;
            f(&mut buf[..n])?;
            left -= n as u64;
        }
        Ok(())
    }

    pub fn read_at(&mut self, at: u64, out: &mut [u8]) -> Result<(), FaultError> {
        self.file.seek(SeekFrom::Start(at)).map_err(spool_fault)?;
        self.file.read_exact(out).map_err(spool_fault)
    }
}

/// The request body of a streamed call, as bytes, until its `close`.
pub struct Body {
    stream: ChunkStream,
    deadline: tokio::time::Instant,
    declared: u64,
    received: u64,
}

impl Body {
    pub fn new(stream: ChunkStream, timeout_ms: u64, declared: u64) -> Self {
        Self {
            stream,
            deadline: tokio::time::Instant::now() + Duration::from_millis(timeout_ms.max(1)),
            declared,
            received: 0,
        }
    }

    /// The next data frame; `None` after a complete body (`close` without
    /// a code, exactly `content_length` bytes). Every other ending is a
    /// fault: an aborted or lost stream, a deadline, or a length other than
    /// the declared one.
    pub async fn next(&mut self) -> Result<Option<Bytes>, FaultError> {
        match self.stream.recv_until(self.deadline).await {
            Some(Chunk::Data(b)) => {
                self.received += b.len() as u64;
                if self.received > self.declared {
                    return Err(bad(format!("streamed body longer than content_length {}", self.declared)));
                }
                Ok(Some(b))
            }
            Some(Chunk::Close(None)) if self.received == self.declared => Ok(None),
            Some(Chunk::Close(None)) => Err(bad(format!("streamed body truncated: {} of {} bytes", self.received, self.declared))),
            Some(Chunk::Close(Some(code))) => Err(bad(format!("streamed body aborted (close {code})"))),
            Some(Chunk::Text(_) | Chunk::Binary(_)) => Err(bad("a streamed rpc body carries data chunks only")),
            None if Instant::now() >= self.deadline.into_std() => Err(FaultError::new(Fault::Uncertain, "streamed body not complete by the deadline")),
            None => Err(bad("streamed body ended without close")),
        }
    }
}

/// Base64 over a byte stream in pieces (carries up to two bytes).
#[derive(Default)]
pub struct B64Encoder {
    carry: Vec<u8>,
}

impl B64Encoder {
    pub fn push(&mut self, b: &[u8]) -> String {
        self.carry.extend_from_slice(b);
        let whole = self.carry.len() / 3 * 3;
        let out = B64.encode(&self.carry[..whole]);
        self.carry.drain(..whole);
        out
    }

    pub fn finish(self) -> String {
        B64.encode(&self.carry)
    }
}

/// Standard padded base64 decoded from text in pieces.
#[derive(Default)]
pub struct B64Decoder {
    carry: Vec<u8>,
    done: bool,
}

impl B64Decoder {
    pub fn push(&mut self, text: &[u8], out: &mut Vec<u8>) -> Result<(), FaultError> {
        if self.done && !text.is_empty() {
            return Err(bad("sealed value: data after base64 padding"));
        }
        self.carry.extend_from_slice(text);
        let whole = self.carry.len() / 4 * 4;
        if whole == 0 {
            return Ok(());
        }
        let group = &self.carry[..whole];
        if group[..whole - 4].contains(&b'=') {
            return Err(bad("sealed value: base64 padding inside the data"));
        }
        if group[whole - 4..].contains(&b'=') {
            self.done = true;
        }
        out.extend_from_slice(&B64.decode(group).map_err(|_| bad("sealed value is not base64"))?);
        self.carry.drain(..whole);
        Ok(())
    }

    pub fn finish(&self) -> Result<(), FaultError> {
        if self.carry.is_empty() {
            Ok(())
        } else {
            Err(bad("sealed value: base64 length is not a multiple of 4"))
        }
    }
}

/// Feed an answer: chunks from `produce` until it returns `Ok(false)`,
/// then `close`; an error ends the stream with close 1011.
pub fn answer_stream<F>(produce: F) -> ChunkStream
where
    F: FnMut(&mut Vec<Bytes>) -> Result<bool, String> + Send + 'static,
{
    let (tx, stream) = ChunkStream::channel(WINDOW);
    let mut produce = produce;
    tokio::spawn(async move {
        let mut out = Vec::new();
        loop {
            // The spool is a local file: a short read per frame.
            let more = produce(&mut out);
            for b in out.drain(..) {
                if tx.send((Chunk::Data(b), Ack::new(|| {}))).await.is_err() {
                    return;
                }
            }
            match more {
                Ok(true) => continue,
                Ok(false) => {
                    let _ = tx.send((Chunk::Close(None), Ack::new(|| {}))).await;
                    return;
                }
                Err(e) => {
                    tracing::error!(target: "ozma_controller::audit", error = %e, "streamed secrets answer cut");
                    let _ = tx.send((Chunk::Close(Some(ozma_capability::streams::CLOSE_ABORTED)), Ack::new(|| {}))).await;
                    return;
                }
            }
        }
    });
    stream
}

/// The spool directory under the key store's state directory.
pub fn default_spool_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("keystore-spool")
}

/// Constant-time tag comparison.
pub fn tag_eq(a: &[u8; TAG], b: &[u8]) -> bool {
    b.len() == TAG && bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chacha20poly1305::aead::{Aead, Payload};

    fn one_shot(alg: StreamAlg, key: &[u8; 32], nonce: &[u8], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        match alg {
            StreamAlg::ChaCha20Poly1305 => chacha20poly1305::ChaCha20Poly1305::new(key.into()).encrypt(nonce.into(), Payload { msg: pt, aad }).unwrap(),
            StreamAlg::XChaCha20Poly1305 => chacha20poly1305::XChaCha20Poly1305::new(key.into()).encrypt(nonce.into(), Payload { msg: pt, aad }).unwrap(),
        }
    }

    /// Any chunking gives the one-shot AEAD's bytes, both algorithms.
    #[test]
    fn incremental_equals_one_shot() {
        let key = [7u8; 32];
        for alg in [StreamAlg::ChaCha20Poly1305, StreamAlg::XChaCha20Poly1305] {
            let nonce = vec![9u8; alg.nonce_len()];
            for (len, aad_len) in [(0usize, 0usize), (1, 0), (15, 3), (16, 16), (17, 1), (64, 0), (1000, 77), (70_001, 40)] {
                let pt: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
                let aad: Vec<u8> = (0..aad_len).map(|i| i as u8).collect();
                let want = one_shot(alg, &key, &nonce, &aad, &pt);
                for piece in [1usize, 7, 16, 63, 4096] {
                    let mut a = StreamAead::new(alg, &key, &nonce, &aad).unwrap();
                    let mut ct = Vec::new();
                    for c in pt.chunks(piece) {
                        let mut b = c.to_vec();
                        a.encrypt(&mut b);
                        ct.extend_from_slice(&b);
                    }
                    ct.extend_from_slice(&a.tag());
                    assert_eq!(ct, want, "{alg:?} len {len} aad {aad_len} piece {piece}");
                    let mut d = StreamAead::new(alg, &key, &nonce, &aad).unwrap();
                    let mut back = ct[..len].to_vec();
                    for c in back.chunks_mut(piece.max(1)) {
                        d.decrypt(c);
                    }
                    assert!(tag_eq(&d.tag(), &ct[len..]));
                    assert_eq!(back, pt);
                }
            }
        }
    }

    #[test]
    fn base64_in_pieces() {
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        for piece in [1usize, 2, 3, 5, 24 * 1024] {
            let mut e = B64Encoder::default();
            let mut text = String::new();
            for c in data.chunks(piece) {
                text.push_str(&e.push(c));
            }
            text.push_str(&e.finish());
            assert_eq!(text, B64.encode(&data));
            let mut d = B64Decoder::default();
            let mut out = Vec::new();
            for c in text.as_bytes().chunks(piece) {
                d.push(c, &mut out).unwrap();
            }
            d.finish().unwrap();
            assert_eq!(out, data);
        }
        let mut d = B64Decoder::default();
        assert!(d.push(b"AA==AAAA", &mut Vec::new()).is_err(), "padding inside");
        let mut d = B64Decoder::default();
        d.push(b"AAA", &mut Vec::new()).unwrap();
        assert!(d.finish().is_err());
    }
}
