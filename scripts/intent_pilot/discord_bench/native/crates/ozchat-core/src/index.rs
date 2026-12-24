//! Persistent byte-offset + row index codec and zero-copy view.
//! Binary layout mirrors ../channel/src/host_optimized.mjs:
//!   header 28B: magic[8]="OZMACH01", version u32, n u32, totalRows u32,
//!               payloadBytes u32, transcriptCrc32 u32
//!   offsets u32[n], lengths u32[n], rowStarts u32[n+1], crcs u32[n],
//!   sorted ids: n * (8-byte zero-padded ascii id + idx u32), trailer crc32 u32
//! All integers little-endian.
use crate::crc32::crc32;
use crate::error::{CoreError, CoreResult, CORRUPT_INDEX};
use crate::manifest::ChannelManifest;

pub const INDEX_MAGIC: &[u8; 8] = b"OZMACH01";
pub const INDEX_VERSION: u32 = 1;
pub const HEADER_BYTES: usize = 28;
pub const TRAILER_BYTES: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct IndexLayout {
    pub offsets: usize,
    pub lengths: usize,
    pub row_starts: usize,
    pub crcs: usize,
    pub sorted: usize,
    pub body_len: usize,
    pub total_bytes: usize,
}

pub fn index_layout(n: usize) -> IndexLayout {
    let offsets = HEADER_BYTES;
    let lengths = offsets + n * 4;
    let row_starts = lengths + n * 4;
    let crcs = row_starts + (n + 1) * 4;
    let sorted = crcs + n * 4;
    let body_len = sorted + n * 12;
    IndexLayout {
        offsets,
        lengths,
        row_starts,
        crcs,
        sorted,
        body_len,
        total_bytes: body_len + TRAILER_BYTES,
    }
}

pub fn encode_id(id: &str) -> [u8; 8] {
    let mut out = [0u8; 8];
    let b = id.as_bytes();
    let n = b.len().min(8);
    out[..n].copy_from_slice(&b[..n]);
    out
}

pub fn decode_id(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes.iter().take(8) {
        if b == 0 {
            break;
        }
        s.push(b as char);
    }
    s
}

#[inline]
fn u32_at(raw: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
}

#[inline]
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Build a full index buffer (body + CRC trailer). Returns (bytes, idx_crc32).
#[allow(clippy::too_many_arguments)]
pub fn build_index(
    offsets: &[u32],
    lengths: &[u32],
    row_starts: &[u32],
    crcs: &[u32],
    ids: &[[u8; 8]],
    total_rows: u32,
    payload_bytes: u32,
    transcript_crc32: u32,
) -> (Vec<u8>, u32) {
    let n = ids.len();
    let lay = index_layout(n);
    let mut buf = vec![0u8; lay.total_bytes];
    buf[..8].copy_from_slice(INDEX_MAGIC);
    put_u32(&mut buf, 8, INDEX_VERSION);
    put_u32(&mut buf, 12, n as u32);
    put_u32(&mut buf, 16, total_rows);
    put_u32(&mut buf, 20, payload_bytes);
    put_u32(&mut buf, 24, transcript_crc32);
    for i in 0..n {
        put_u32(&mut buf, lay.offsets + i * 4, offsets[i]);
        put_u32(&mut buf, lay.lengths + i * 4, lengths[i]);
        put_u32(&mut buf, lay.crcs + i * 4, crcs[i]);
        put_u32(&mut buf, lay.row_starts + i * 4, row_starts[i]);
    }
    put_u32(&mut buf, lay.row_starts + n * 4, row_starts[n]);
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| ids[a].cmp(&ids[b]));
    for (k, &idx) in order.iter().enumerate() {
        let off = lay.sorted + k * 12;
        buf[off..off + 8].copy_from_slice(&ids[idx]);
        put_u32(&mut buf, off + 8, idx as u32);
    }
    let idx_crc = crc32(&buf[..lay.body_len]);
    put_u32(&mut buf, lay.body_len, idx_crc);
    (buf, idx_crc)
}

/// Compact owned index arrays for the active channel (decoded once at switch time).
#[derive(Clone, Debug)]
pub struct ParsedIndex {
    pub n: usize,
    pub total_rows: u32,
    pub payload_bytes: u32,
    pub transcript_crc32: u32,
    pub offsets: Vec<u32>,
    pub lengths: Vec<u32>,
    pub row_starts: Vec<u32>,
    pub crcs: Vec<u32>,
    pub sorted: Vec<u8>,
}

impl ParsedIndex {
    pub fn from_validated(raw: &[u8], view: &IndexView) -> Self {
        let n = view.n;
        let lay = view.lay;
        let mut offsets = Vec::with_capacity(n);
        let mut lengths = Vec::with_capacity(n);
        let mut row_starts = Vec::with_capacity(n + 1);
        let mut crcs = Vec::with_capacity(n);
        for i in 0..n {
            offsets.push(u32_at(raw, lay.offsets + i * 4));
            lengths.push(u32_at(raw, lay.lengths + i * 4));
            crcs.push(u32_at(raw, lay.crcs + i * 4));
        }
        for i in 0..=n {
            row_starts.push(u32_at(raw, lay.row_starts + i * 4));
        }
        let sorted = raw[lay.sorted..lay.sorted + n * 12].to_vec();
        ParsedIndex {
            n,
            total_rows: view.total_rows,
            payload_bytes: view.payload_bytes,
            transcript_crc32: view.transcript_crc32,
            offsets,
            lengths,
            row_starts,
            crcs,
            sorted,
        }
    }

    #[inline]
    pub fn row_start(&self, i: usize) -> u32 {
        self.row_starts[i]
    }

    pub fn upper_bound_row_starts(&self, value: u32) -> usize {
        let mut lo = 0usize;
        let mut hi = self.n + 1;
        let rs = &self.row_starts;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if rs[mid] <= value {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn find_id(&self, id: &str) -> Option<usize> {
        let key = encode_id(id);
        if self.n == 0 {
            return None;
        }
        let mut lo: isize = 0;
        let mut hi: isize = self.n as isize - 1;
        while lo <= hi {
            let mid = ((lo + hi) >> 1) as usize;
            let off = mid * 12;
            let entry = &self.sorted[off..off + 8];
            if entry == key.as_slice() {
                return Some(u32_at(&self.sorted, off + 8) as usize);
            }
            if entry < key.as_slice() {
                lo = mid as isize + 1;
            } else {
                hi = mid as isize - 1;
            }
        }
        None
    }
}

/// Validate an index buffer and decode it into compact owned arrays.
pub fn parse_validated(raw: &[u8], m: &ChannelManifest, channel: &str) -> CoreResult<ParsedIndex> {
    let view = IndexView::validate(raw, m, channel)?;
    Ok(ParsedIndex::from_validated(raw, &view))
}

#[derive(Clone, Copy, Debug)]
pub struct IndexView<'a> {
    raw: &'a [u8],
    pub n: usize,
    lay: IndexLayout,
    pub total_rows: u32,
    pub payload_bytes: u32,
    pub transcript_crc32: u32,
}

impl<'a> IndexView<'a> {
    pub fn validate(raw: &'a [u8], m: &ChannelManifest, channel: &str) -> CoreResult<Self> {
        let n = m.message_count as usize;
        let lay = index_layout(n);
        if raw.len() != lay.total_bytes {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!(
                    "index size {} != expected {} for {}",
                    raw.len(),
                    lay.total_bytes,
                    channel
                ),
            ));
        }
        let stored_crc = u32_at(raw, lay.body_len);
        if crc32(&raw[..lay.body_len]) != stored_crc {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!("index checksum mismatch for {channel}"),
            ));
        }
        if &raw[..8] != INDEX_MAGIC || u32_at(raw, 8) != INDEX_VERSION {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!("index magic/version mismatch for {channel}"),
            ));
        }
        let hdr_n = u32_at(raw, 12);
        let hdr_rows = u32_at(raw, 16);
        let hdr_payload = u32_at(raw, 20);
        let hdr_crc = u32_at(raw, 24);
        if hdr_n as usize != n
            || hdr_rows != m.total_rows
            || hdr_payload != m.payload_bytes
            || hdr_crc != m.transcript_crc32
        {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!("index header does not match manifest for {channel}"),
            ));
        }
        let row_start = |i: usize| u32_at(raw, lay.row_starts + i * 4);
        if row_start(0) != 0 || row_start(n) != m.total_rows {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!("rowStarts endpoints invalid for {channel}"),
            ));
        }
        let mut expected_off: u64 = 0;
        let mut prev_id: Option<[u8; 8]> = None;
        for i in 0..n {
            if row_start(i + 1) < row_start(i) {
                return Err(CoreError::new(
                    CORRUPT_INDEX,
                    format!("rowStarts not monotonic for {channel}"),
                ));
            }
            let off = u32_at(raw, lay.offsets + i * 4);
            let len = u32_at(raw, lay.lengths + i * 4);
            if off as u64 != expected_off {
                return Err(CoreError::new(
                    CORRUPT_INDEX,
                    format!("offset chain broken at {i} for {channel}"),
                ));
            }
            if off as u64 + len as u64 + 1 > m.payload_bytes as u64 {
                return Err(CoreError::new(
                    CORRUPT_INDEX,
                    format!("record {i} exceeds payload for {channel}"),
                ));
            }
            expected_off = off as u64 + len as u64 + 1;
            let s_off = lay.sorted + i * 12;
            let mut id_bytes = [0u8; 8];
            id_bytes.copy_from_slice(&raw[s_off..s_off + 8]);
            let idx = u32_at(raw, s_off + 8);
            if id_bytes[0] == 0 || idx as usize >= n {
                return Err(CoreError::new(
                    CORRUPT_INDEX,
                    format!("bad sorted id entry {i} for {channel}"),
                ));
            }
            if let Some(prev) = prev_id {
                if !(prev < id_bytes) {
                    return Err(CoreError::new(
                        CORRUPT_INDEX,
                        format!("sorted id table not sorted at {i} for {channel}"),
                    ));
                }
            }
            prev_id = Some(id_bytes);
        }
        if expected_off != m.payload_bytes as u64 {
            return Err(CoreError::new(
                CORRUPT_INDEX,
                format!(
                    "payload length chain mismatch for {channel}: {} vs {}",
                    expected_off, m.payload_bytes
                ),
            ));
        }
        Ok(IndexView {
            raw,
            n,
            lay,
            total_rows: hdr_rows,
            payload_bytes: hdr_payload,
            transcript_crc32: hdr_crc,
        })
    }

    #[inline]
    pub fn offset(&self, i: usize) -> u32 {
        u32_at(self.raw, self.lay.offsets + i * 4)
    }
    #[inline]
    pub fn length(&self, i: usize) -> u32 {
        u32_at(self.raw, self.lay.lengths + i * 4)
    }
    #[inline]
    pub fn row_start(&self, i: usize) -> u32 {
        u32_at(self.raw, self.lay.row_starts + i * 4)
    }
    #[inline]
    pub fn crc(&self, i: usize) -> u32 {
        u32_at(self.raw, self.lay.crcs + i * 4)
    }
    #[inline]
    pub fn sorted_id(&self, i: usize) -> String {
        let s_off = self.lay.sorted + i * 12;
        decode_id(&self.raw[s_off..s_off + 8])
    }

    /// Same as upperBound(rowStarts, n+1, value) in host_optimized.mjs.
    pub fn upper_bound_row_starts(&self, value: u32) -> usize {
        let mut lo = 0usize;
        let mut hi = self.n + 1;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if self.row_start(mid) <= value {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn find_id(&self, id: &str) -> Option<usize> {
        let key = encode_id(id);
        if self.n == 0 {
            return None;
        }
        let mut lo: isize = 0;
        let mut hi: isize = self.n as isize - 1;
        while lo <= hi {
            let mid = ((lo + hi) >> 1) as usize;
            let off = self.lay.sorted + mid * 12;
            let entry = &self.raw[off..off + 8];
            if entry == key.as_slice() {
                return Some(u32_at(self.raw, off + 8) as usize);
            }
            if entry < key.as_slice() {
                lo = mid as isize + 1;
            } else {
                hi = mid as isize - 1;
            }
        }
        None
    }
}
