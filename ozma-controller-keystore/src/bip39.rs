// SPDX-License-Identifier: AGPL-3.0-only
//! BIP39 for the `export` method of `key_store.py`: 24 English words encode
//! the 32-byte master key (256 bits of entropy, 8-bit SHA-256 checksum).
//!
//! The word list is the standard BIP39 English list (`data/bip39-english.txt`,
//! SHA-256 `2f5eed53…24dbda`), the one the Python `mnemonic` package ships.
//! Without `mnemonic` installed, `key_store.py` writes and reads the key as a
//! single hex token instead; [`decode`] accepts both forms.

use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use zeroize::Zeroizing;

const WORDLIST: &str = include_str!("../data/bip39-english.txt");
pub const WORDLIST_SHA256: &str = "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda";

fn words() -> &'static [&'static str] {
    static W: OnceLock<Vec<&'static str>> = OnceLock::new();
    W.get_or_init(|| WORDLIST.lines().collect())
}

/// 24 words for a 32-byte key.
pub fn encode(key: &[u8; 32]) -> Vec<String> {
    let checksum = Sha256::digest(key)[0];
    let mut bits = Zeroizing::new(Vec::with_capacity(264));
    for b in key.iter().chain(std::iter::once(&checksum)) {
        for i in (0..8).rev() {
            bits.push((b >> i) & 1);
        }
    }
    bits.chunks(11)
        .map(|c| words()[c.iter().fold(0usize, |a, b| (a << 1) | *b as usize)].to_string())
        .collect()
}

/// The 32-byte key from 24 BIP39 words or from `key_store.py`'s single-token
/// hex fallback. `None` for unknown words, a bad checksum or another length.
pub fn decode(input: &[String]) -> Option<Zeroizing<[u8; 32]>> {
    if input.len() == 1 {
        let raw = Zeroizing::new(crate::fsio::unhex(input[0].trim())?);
        let key: [u8; 32] = raw.as_slice().try_into().ok()?;
        return Some(Zeroizing::new(key));
    }
    if input.len() != 24 {
        return None;
    }
    let mut bits = Zeroizing::new(Vec::with_capacity(264));
    for w in input {
        let idx = words().binary_search(&w.as_str()).ok()?;
        for i in (0..11).rev() {
            bits.push(((idx >> i) & 1) as u8);
        }
    }
    let mut key = Zeroizing::new([0u8; 32]);
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = bits[i * 8..i * 8 + 8].iter().fold(0u8, |a, b| (a << 1) | b);
    }
    let checksum = bits[256..264].iter().fold(0u8, |a, b| (a << 1) | b);
    (Sha256::digest(*key)[0] == checksum).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordlist_is_the_standard_list() {
        assert_eq!(words().len(), 2048);
        assert_eq!(crate::fsio::hex(&Sha256::digest(WORDLIST.as_bytes())), WORDLIST_SHA256);
        assert!(words().windows(2).all(|w| w[0] < w[1]), "binary search needs a sorted list");
    }

    #[test]
    fn reference_vector_and_round_trip() {
        // BIP39 test vector: 256-bit entropy 0x7f…7f.
        let key = [0x7fu8; 32];
        let w = encode(&key);
        assert_eq!(
            w.join(" "),
            "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title"
        );
        assert_eq!(*decode(&w).unwrap(), key);
        let mut bad = w.clone();
        bad[23] = "zoo".into();
        assert!(decode(&bad).is_none());
        assert_eq!(*decode(&[crate::fsio::hex(&key)]).unwrap(), key);
        assert!(decode(&["00".into()]).is_none());
    }
}
