//! Hashing helpers shared by renderer and hosts (pure Rust, wasm-safe).
use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex(&h.finalize())
}

pub struct Sha256Acc {
    h: Sha256,
}

impl Sha256Acc {
    pub fn new() -> Self {
        Self { h: Sha256::new() }
    }
    pub fn update(&mut self, bytes: &[u8]) {
        self.h.update(bytes);
    }
    pub fn finish_hex(self) -> String {
        hex(&self.h.finalize())
    }
}

impl Default for Sha256Acc {
    fn default() -> Self {
        Self::new()
    }
}

pub fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// FNV-1a 32-bit over UTF-16 code units (matches fnv1a() in shared/prng.mjs).
pub fn fnv1a_utf16(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for unit in s.encode_utf16() {
        h ^= unit as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}
