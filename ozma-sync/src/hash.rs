//! BLAKE3 hashing and Zstd block compression with integrity verification.

use crate::SyncError;

/// Returns the lowercase 64-character hex BLAKE3 digest of `data`.
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Compresses a raw chunk with Zstd at the given compression `level` (e.g. `3`).
pub fn compress_block(data: &[u8], level: i32) -> Result<Vec<u8>, SyncError> {
    zstd::stream::encode_all(data, level).map_err(|err| SyncError::Compression(err.to_string()))
}

/// Decompresses a Zstd-compressed block and verifies its BLAKE3 digest matches `expected_hex`.
pub fn decompress_block(compressed: &[u8], expected_hex: &str) -> Result<Vec<u8>, SyncError> {
    let raw = zstd::stream::decode_all(compressed)
        .map_err(|err| SyncError::Compression(err.to_string()))?;
    let actual = blake3_hex(&raw);
    if actual != expected_hex {
        return Err(SyncError::HashMismatch {
            expected: expected_hex.to_string(),
            actual,
        });
    }
    Ok(raw)
}
