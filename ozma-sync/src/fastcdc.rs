//! Gear rolling-hash FastCDC content-defined chunker.

use serde::{Deserialize, Serialize};

/// Parameters controlling FastCDC chunk boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkParams {
    /// Minimum chunk size in bytes before boundary detection begins.
    pub min_size: usize,
    /// Target average chunk size in bytes.
    pub avg_size: usize,
    /// Maximum chunk size in bytes (hard cut point).
    pub max_size: usize,
}

impl Default for ChunkParams {
    fn default() -> Self {
        Self {
            min_size: 16 * 1024,
            avg_size: 64 * 1024,
            max_size: 256 * 1024,
        }
    }
}

impl ChunkParams {
    fn normalized(self) -> Self {
        let min_size = self.min_size.max(1);
        let avg_size = self.avg_size.max(min_size);
        let max_size = self.max_size.max(avg_size);
        Self {
            min_size,
            avg_size,
            max_size,
        }
    }
}

/// Deterministic 256-entry 64-bit Gear table generated via SplitMix64.
const GEAR_TABLE: [u64; 256] = {
    let mut table = [0u64; 256];
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut i = 0;
    while i < 256 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        table[i] = z ^ (z >> 31);
        i += 1;
    }
    table
};

/// Splits `data` into content-defined slices using FastCDC with normalized chunking.
///
/// Prepending bytes at offset 0 only shifts the prefix chunks until the Gear rolling
/// hash realigns at a natural cut point, preserving all downstream chunks.
pub fn chunk_bytes(data: &[u8], params: ChunkParams) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }

    let params = params.normalized();
    if data.len() <= params.min_size {
        return vec![data];
    }

    let avg_bits = params.avg_size.max(2).ilog2();
    // Normalized chunking: stricter mask below avg_size, looser mask at/above avg_size.
    let mask_s = (1u64 << (avg_bits + 1).min(63)) - 1;
    let mask_l = (1u64 << avg_bits.saturating_sub(1).max(1)) - 1;

    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < data.len() {
        let remaining = data.len() - start;
        if remaining <= params.min_size {
            chunks.push(&data[start..]);
            break;
        }

        let limit = remaining.min(params.max_size);
        let normal_point = limit.min(params.avg_size);
        let mut fp: u64 = 0;
        let mut cut = limit;

        // Skip 0..min_size, then scan up to normal_point with stricter mask_s.
        let mut i = params.min_size;
        while i < normal_point {
            fp = (fp << 1).wrapping_add(GEAR_TABLE[data[start + i] as usize]);
            if (fp & mask_s) == 0 {
                cut = i + 1;
                break;
            }
            i += 1;
        }

        // If no cut found before normal_point, scan normal_point..limit with looser mask_l.
        if cut == limit {
            while i < limit {
                fp = (fp << 1).wrapping_add(GEAR_TABLE[data[start + i] as usize]);
                if (fp & mask_l) == 0 {
                    cut = i + 1;
                    break;
                }
                i += 1;
            }
        }

        chunks.push(&data[start..start + cut]);
        start += cut;
    }

    chunks
}
