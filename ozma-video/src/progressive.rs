// SPDX-License-Identifier: AGPL-3.0-only
//! Initial packed RGBA8 frame, most significant two bits per channel first.
//! The transport must authenticate the manifest and bind it to the intended
//! frame. FNV-1a checks detect accidental damage; they are not authentication.
//! One manifest (little endian width, height, four operation checks, frame
//! check) precedes four ordered operations (index byte, one byte per pixel).
//! The original plan costs raw + 52 bytes. The separate [`StreamEncoder`]
//! format supports optional per-pass compression and incremental delivery.

pub const MANIFEST_BYTES: usize = 48;
pub const PASSES: usize = 4;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Dimensions,
    FrameLength,
    Budget,
    Allocation,
    Operation,
    Integrity,
}

/// The caller supplies the consumer's authority. Tolerance is an absolute
/// per-channel bound on stored bytes (including alpha), before compositing.
#[derive(Clone, Copy)]
pub enum Authority {
    Exact,
    Preview { max_abs_error: u8 },
}

pub struct Plan {
    pub manifest: [u8; MANIFEST_BYTES],
    pub operations: [Vec<u8>; PASSES],
}

fn pixels(width: u32, height: u32, budget: usize) -> Result<usize, Error> {
    if !(1..=8192).contains(&width)
        || !(1..=8192).contains(&height)
        || width * height > 16 * 1024 * 1024
    {
        return Err(Error::Dimensions);
    }
    let n = (width * height) as usize;
    if MANIFEST_BYTES + PASSES * (1 + n) > budget {
        return Err(Error::Budget);
    }
    Ok(n)
}

fn check(bytes: &[u8]) -> u64 {
    extend_check(0xcbf29ce484222325, bytes)
}

fn extend_check(seed: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(seed, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

fn packed(rgba: &[u8], pass: usize) -> impl Iterator<Item = u8> + '_ {
    let shift = 6 - 2 * pass;
    rgba.as_chunks::<4>().0.iter().map(move |p| {
        let two = |c: u8| (c >> shift) & 3;
        two(p[0]) | two(p[1]) << 2 | two(p[2]) << 4 | two(p[3]) << 6
    })
}

/// Reject over-budget plans before allocating. At most 64 MiB + 4 bytes
/// of operation data, in addition to the caller's source.
pub fn encode(width: u32, height: u32, rgba: &[u8], budget: usize) -> Result<Plan, Error> {
    let n = pixels(width, height, budget)?;
    if rgba.len() != n * 4 {
        return Err(Error::FrameLength);
    }
    let mut manifest = [0; MANIFEST_BYTES];
    manifest[..4].copy_from_slice(&width.to_le_bytes());
    manifest[4..8].copy_from_slice(&height.to_le_bytes());
    let mut operations: [Vec<u8>; PASSES] = Default::default();
    for (i, op) in operations.iter_mut().enumerate() {
        op.try_reserve_exact(n + 1).map_err(|_| Error::Allocation)?;
        op.push(i as u8);
        op.extend(packed(rgba, i));
        manifest[8 + i * 8..16 + i * 8].copy_from_slice(&check(op).to_le_bytes());
    }
    manifest[40..].copy_from_slice(&check(rgba).to_le_bytes());
    Ok(Plan {
        manifest,
        operations,
    })
}

pub struct Decoder {
    dimensions: (u32, u32),
    checks: [u64; 5],
    next: usize,
    rgba: Vec<u8>,
}

impl Decoder {
    /// Reserve one output frame. Budget covers the complete encoded plan.
    pub fn new(manifest: &[u8; MANIFEST_BYTES], budget: usize) -> Result<Self, Error> {
        let width = u32::from_le_bytes(manifest[..4].try_into().unwrap());
        let height = u32::from_le_bytes(manifest[4..8].try_into().unwrap());
        let n = pixels(width, height, budget)?;
        let checks = std::array::from_fn(|i| {
            u64::from_le_bytes(manifest[8 + i * 8..16 + i * 8].try_into().unwrap())
        });
        Self::allocate(width, height, n, checks)
    }

    fn allocate(width: u32, height: u32, n: usize, checks: [u64; 5]) -> Result<Self, Error> {
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(n * 4)
            .map_err(|_| Error::Allocation)?;
        rgba.resize(n * 4, 0);
        Ok(Self {
            dimensions: (width, height),
            checks,
            next: 0,
            rgba,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.dimensions
    }

    pub fn max_abs_error(&self) -> Option<u8> {
        [63, 15, 3, 0].get(self.next.checked_sub(1)?).copied()
    }

    pub fn frame(&self, authority: Authority) -> Option<&[u8]> {
        let bound = self.max_abs_error()?;
        match authority {
            Authority::Exact if self.next == PASSES => Some(&self.rgba),
            Authority::Preview { max_abs_error } if bound <= max_abs_error => Some(&self.rgba),
            _ => None,
        }
    }

    /// One bounded operation, no allocation. On any error the previous
    /// preview remains intact. The caller controls retries and scheduling.
    pub fn apply(&mut self, op: &[u8], budget: usize) -> Result<(), Error> {
        if op.len() > budget {
            return Err(Error::Budget);
        }
        if self.next == PASSES || op.len() != self.rgba.len() / 4 + 1 || op[0] != self.next as u8 {
            return Err(Error::Operation);
        }
        if check(op) != self.checks[self.next] {
            return Err(Error::Integrity);
        }
        self.commit(op[1..].iter().copied(), self.checks[PASSES])
    }

    fn commit(&mut self, values: impl Iterator<Item = u8>, frame_check: u64) -> Result<(), Error> {
        let shift = 6 - 2 * self.next;
        for (p, bits) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            for (i, c) in p.iter_mut().enumerate() {
                *c |= ((bits >> (2 * i)) & 3) << shift;
            }
        }
        if shift == 0 && check(&self.rgba) != frame_check {
            for c in &mut self.rgba {
                *c &= !3;
            }
            return Err(Error::Integrity);
        }
        self.next += 1;
        Ok(())
    }
}

pub const STREAM_HEADER_BYTES: usize = 12;
const RECORD_PREFIX: usize = 6;
const RECORD_OVERHEAD: usize = RECORD_PREFIX + 8;
/// Worst-case wire bytes beyond the source, including the final frame check.
pub const STREAM_OVERHEAD: usize = STREAM_HEADER_BYTES + PASSES * RECORD_OVERHEAD + 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    Raw,
    /// Use (nonzero u8 count, value) pairs only when strictly smaller.
    Rle,
}

fn stream_pixels(width: u32, height: u32, budget: usize) -> Result<usize, Error> {
    let n = pixels(width, height, usize::MAX)?;
    if budget < 4 * n + STREAM_OVERHEAD {
        return Err(Error::Budget);
    }
    Ok(n)
}

/// Pull one pass at a time from a borrowed RGBA8 frame. Construction checks
/// the worst-case wire budget without scanning the source. The caller must
/// authenticate the header and records together with the frame identity.
/// Header: `OZP1`, width and height (u32 LE). Records: zero-based index,
/// codec (0 raw, 1 RLE), payload length (u32 LE), payload, final pass only
/// RGBA check (u64 LE), then cumulative FNV over header and all records
/// excluding cumulative checks (u64 LE). No later pass is prepared in advance.
pub struct StreamEncoder<'a> {
    header: [u8; STREAM_HEADER_BYTES],
    rgba: &'a [u8],
    next: usize,
    chain: u64,
    record: Vec<u8>,
}

impl<'a> StreamEncoder<'a> {
    pub fn new(width: u32, height: u32, rgba: &'a [u8], budget: usize) -> Result<Self, Error> {
        let n = stream_pixels(width, height, budget)?;
        if rgba.len() != n * 4 {
            return Err(Error::FrameLength);
        }
        let mut header = *b"OZP1........";
        header[4..8].copy_from_slice(&width.to_le_bytes());
        header[8..].copy_from_slice(&height.to_le_bytes());
        Ok(Self {
            header,
            rgba,
            next: 0,
            chain: check(&header),
            record: Vec::new(),
        })
    }

    pub fn header(&self) -> &[u8; STREAM_HEADER_BYTES] {
        &self.header
    }

    /// Reuses one buffer of at most pixel count + 22 bytes. Returns None
    /// after four records. An unsuccessful RLE attempt repacks this pass raw.
    pub fn next_pass(&mut self, compression: Compression) -> Result<Option<&[u8]>, Error> {
        if self.next == PASSES {
            return Ok(None);
        }
        let n = self.rgba.len() / 4;
        let out = &mut self.record;
        out.clear();
        out.try_reserve_exact(n + RECORD_OVERHEAD + 8)
            .map_err(|_| Error::Allocation)?;
        out.extend_from_slice(&[self.next as u8, 0, 0, 0, 0, 0]);
        if compression == Compression::Rle && self.try_runs(n) {
            self.record[1] = 1;
        } else {
            self.record.truncate(RECORD_PREFIX);
            self.record.extend(packed(self.rgba, self.next));
        }
        let out = &mut self.record;
        let len = (out.len() - RECORD_PREFIX) as u32;
        out[2..6].copy_from_slice(&len.to_le_bytes());
        if self.next + 1 == PASSES {
            out.extend_from_slice(&check(self.rgba).to_le_bytes());
        }
        self.chain = extend_check(self.chain, out);
        out.extend_from_slice(&self.chain.to_le_bytes());
        self.next += 1;
        Ok(Some(out))
    }

    fn try_runs(&mut self, n: usize) -> bool {
        let mut values = packed(self.rgba, self.next).peekable();
        while let Some(value) = values.next() {
            if self.record.len() + 2 >= RECORD_PREFIX + n {
                return false;
            }
            let mut count = 1u8;
            while count < u8::MAX && values.next_if_eq(&value).is_some() {
                count += 1;
            }
            self.record.extend_from_slice(&[count, value]);
        }
        true
    }
}

/// Holds one output frame. Each apply borrows a complete record; no scratch
/// allocation or partial record buffering. Errors leave the last preview intact.
pub struct StreamDecoder {
    decoder: Decoder,
    chain: u64,
}

impl StreamDecoder {
    pub fn new(header: &[u8; STREAM_HEADER_BYTES], budget: usize) -> Result<Self, Error> {
        if &header[..4] != b"OZP1" {
            return Err(Error::Operation);
        }
        let width = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let height = u32::from_le_bytes(header[8..].try_into().unwrap());
        let n = stream_pixels(width, height, budget)?;
        Ok(Self {
            decoder: Decoder::allocate(width, height, n, [0; 5])?,
            chain: check(header),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.decoder.dimensions()
    }
    pub fn max_abs_error(&self) -> Option<u8> {
        self.decoder.max_abs_error()
    }
    pub fn frame(&self, authority: Authority) -> Option<&[u8]> {
        self.decoder.frame(authority)
    }

    /// Budget covers this record's wire bytes. Validate length, checksum and
    /// exact expansion before writing any pixels.
    pub fn apply(&mut self, record: &[u8], budget: usize) -> Result<(), Error> {
        if record.len() > budget {
            return Err(Error::Budget);
        }
        let pass = self.decoder.next;
        if pass == PASSES || record.len() < RECORD_OVERHEAD || record[0] != pass as u8 {
            return Err(Error::Operation);
        }
        let n = self.decoder.rgba.len() / 4;
        let len = u32::from_le_bytes(record[2..6].try_into().unwrap()) as usize;
        let last = pass + 1 == PASSES;
        if len > n || record.len() != RECORD_OVERHEAD + len + if last { 8 } else { 0 } {
            return Err(Error::Operation);
        }
        let (body, tag) = record.split_at(record.len() - 8);
        let chain = extend_check(self.chain, body);
        if tag != chain.to_le_bytes() {
            return Err(Error::Integrity);
        }
        let (data, tail) = body[RECORD_PREFIX..].split_at(len);
        let expected = if last {
            u64::from_le_bytes(tail.try_into().unwrap())
        } else {
            0
        };
        match record[1] {
            0 if len == n => self.decoder.commit(data.iter().copied(), expected)?,
            1 if len < n && len.is_multiple_of(2) => {
                let runs = data.as_chunks::<2>().0;
                let mut remaining = n;
                for &[count, _] in runs {
                    if count == 0 {
                        return Err(Error::Operation);
                    }
                    remaining = remaining
                        .checked_sub(count as usize)
                        .ok_or(Error::Operation)?;
                }
                if remaining != 0 {
                    return Err(Error::Operation);
                }
                self.decoder.commit(
                    runs.iter()
                        .flat_map(|&[count, value]| std::iter::repeat_n(value, count as usize)),
                    expected,
                )?;
            }
            _ => return Err(Error::Operation),
        }
        self.chain = chain;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Authority::{Exact, Preview};

    #[test]
    fn stream_mixed_passes_and_limits() {
        let src: Vec<_> = (0..513)
            .flat_map(|x| [252 | (x & 3) as u8, 11, 42, 255])
            .collect();
        let cost = src.len() + STREAM_OVERHEAD;
        assert!(matches!(
            StreamEncoder::new(513, 1, &src, cost - 1),
            Err(Error::Budget)
        ));
        assert!(matches!(
            StreamEncoder::new(513, 1, &[], cost),
            Err(Error::FrameLength)
        ));
        let mut enc = StreamEncoder::new(513, 1, &src, cost).unwrap();
        assert!(matches!(
            StreamDecoder::new(enc.header(), cost - 1),
            Err(Error::Budget)
        ));
        let mut dec = StreamDecoder::new(enc.header(), cost).unwrap();
        assert_eq!(dec.dimensions(), (513, 1));
        assert_eq!(dec.max_abs_error(), None);
        for (i, bound) in [63, 15, 3, 0].into_iter().enumerate() {
            let mode = if i == 1 {
                Compression::Raw
            } else {
                Compression::Rle
            };
            let op = enc.next_pass(mode).unwrap().unwrap();
            assert_eq!(op[1], [1, 0, 1, 0][i]);
            assert!(dec.frame(Exact).is_none());
            assert_eq!(dec.apply(op, op.len() - 1), Err(Error::Budget));
            for end in 0..op.len() {
                assert_eq!(dec.apply(&op[..end], cost), Err(Error::Operation));
            }
            let mut damaged = op.to_vec();
            damaged[6] ^= 1;
            assert_eq!(dec.apply(&damaged, cost), Err(Error::Integrity));
            dec.apply(op, op.len()).unwrap();
            assert_eq!(dec.apply(op, cost), Err(Error::Operation));
            assert_eq!(dec.max_abs_error(), Some(bound));
            let preview = dec
                .frame(Preview {
                    max_abs_error: bound,
                })
                .unwrap();
            assert!(preview
                .iter()
                .zip(&src)
                .all(|(x, y)| x.abs_diff(*y) <= bound));
        }
        assert_eq!(dec.frame(Exact), Some(src.as_slice()));
        assert!(enc.next_pass(Compression::Raw).unwrap().is_none());
    }

    #[test]
    fn stream_invalid_runs_and_final_check_are_retryable() {
        let mut enc = StreamEncoder::new(16, 1, &[255; 64], 200).unwrap();
        let mut dec = StreamDecoder::new(enc.header(), 200).unwrap();
        for i in 0..PASSES {
            let op = enc.next_pass(Compression::Rle).unwrap().unwrap();
            for count in [0, 15, 17] {
                let mut bad = op[..op.len() - 8].to_vec();
                bad[6] = count;
                bad.extend_from_slice(&extend_check(dec.chain, &bad).to_le_bytes());
                assert_eq!(dec.apply(&bad, 200), Err(Error::Operation));
            }
            if i == 3 {
                let mut bad = op[..op.len() - 8].to_vec();
                bad[8] ^= 1;
                bad.extend_from_slice(&extend_check(dec.chain, &bad).to_le_bytes());
                assert_eq!(dec.apply(&bad, 200), Err(Error::Integrity));
                assert_eq!(
                    dec.frame(Preview { max_abs_error: 3 }),
                    Some(&[252; 64][..])
                );
                assert!(dec.frame(Exact).is_none());
            }
            dec.apply(op, 200).unwrap();
        }
        assert_eq!(dec.frame(Exact), Some(&[255; 64][..]));
    }

    #[test]
    fn deterministic_bounds_and_authority() {
        let src: Vec<_> = (0..=255)
            .flat_map(|v| [v, 255 - v, v ^ 73, v ^ 129])
            .collect();
        let cost = src.len() + 52;
        let plan = encode(1, 256, &src, cost).unwrap();
        let again = encode(1, 256, &src, cost).unwrap();
        assert_eq!(plan.manifest, again.manifest);
        assert_eq!(plan.operations, again.operations);
        let mut d = Decoder::new(&plan.manifest, cost).unwrap();
        assert_eq!(d.dimensions(), (1, 256));
        assert!(d.frame(Preview { max_abs_error: 255 }).is_none());
        for (op, bound) in plan.operations.iter().zip([63, 15, 3, 0]) {
            assert!(d.frame(Exact).is_none());
            d.apply(op, op.len()).unwrap();
            let preview = d
                .frame(Preview {
                    max_abs_error: bound,
                })
                .unwrap();
            assert_eq!(
                preview.iter().zip(&src).map(|(x, y)| x.abs_diff(*y)).max(),
                Some(bound)
            );
            if bound > 0 {
                assert!(d
                    .frame(Preview {
                        max_abs_error: bound - 1
                    })
                    .is_none());
            }
        }
        assert_eq!(d.frame(Exact), Some(src.as_slice()));
        assert_eq!(d.apply(&[4, 0], 2), Err(Error::Operation));
    }

    #[test]
    fn reject_invalid_or_over_budget_before_commit() {
        for (w, h) in [(0, 1), (8193, 1), (8192, 2049), (u32::MAX, u32::MAX)] {
            assert!(matches!(
                encode(w, h, &[], usize::MAX),
                Err(Error::Dimensions)
            ));
        }
        assert!(matches!(encode(1, 1, &[], 56), Err(Error::FrameLength)));
        assert!(matches!(encode(1, 1, &[0; 4], 55), Err(Error::Budget)));
        let mut plan = encode(1, 1, &[255; 4], 56).unwrap();
        assert!(matches!(
            Decoder::new(&plan.manifest, 55),
            Err(Error::Budget)
        ));
        plan.manifest[40] ^= 1;
        let mut d = Decoder::new(&plan.manifest, 56).unwrap();
        let ops = &plan.operations;
        assert_eq!(d.apply(&ops[0], 1), Err(Error::Budget));
        assert_eq!(d.apply(&ops[1], 2), Err(Error::Operation));
        assert_eq!(d.apply(&[], 2), Err(Error::Operation));
        assert_eq!(d.apply(&[0, 0], 2), Err(Error::Integrity));
        for op in &ops[..3] {
            d.apply(op, 2).unwrap();
            assert_eq!(d.apply(op, 2), Err(Error::Operation));
        }
        assert_eq!(d.apply(&ops[3], 2), Err(Error::Integrity));
        assert!(d.frame(Exact).is_none());
        assert_eq!(d.frame(Preview { max_abs_error: 3 }), Some(&[252; 4][..]));
    }

    #[test]
    #[ignore = "native release timing sample"]
    fn sample_1080p() {
        use std::{hint::black_box, time::Instant};
        let src: Vec<u8> = (0..1080)
            .flat_map(|y| {
                (0..1920).flat_map(move |x| [(x / 8) as u8, (y / 5) as u8, (x ^ y) as u8, 255])
            })
            .collect();
        let n = src.len();
        let mut samples = Vec::new();
        for _ in 0..9 {
            let start = Instant::now();
            let raw = black_box(src.clone());
            let copy = start.elapsed();
            assert_eq!(raw, src);
            let start = Instant::now();
            let plan = encode(1920, 1080, &src, n + 52).unwrap();
            let enc = start.elapsed();
            let start = Instant::now();
            let mut d = Decoder::new(&plan.manifest, n + 52).unwrap();
            d.apply(&plan.operations[0], n).unwrap();
            let first = start.elapsed();
            for op in &plan.operations[1..] {
                d.apply(op, n).unwrap();
            }
            let full = start.elapsed();
            assert_eq!(d.frame(Exact), Some(src.as_slice()));
            samples.push([copy, enc, first, full]);
        }
        let medians = [0, 1, 2, 3].map(|i| {
            samples.sort_by_key(|s| s[i]);
            samples[4][i]
        });
        eprintln!("raw/preview/full bytes: {n}/{}/{}; median of 9 raw clone/encode/first decode/full decode: {medians:?}",n/4+49,n+52);
        for mode in [Compression::Raw, Compression::Rle] {
            let mut samples = Vec::new();
            let mut sizes = [0; PASSES];
            for _ in 0..9 {
                let budget = n + STREAM_OVERHEAD;
                let start = Instant::now();
                let mut enc = StreamEncoder::new(1920, 1080, &src, budget).unwrap();
                let header = *enc.header();
                let first = enc.next_pass(mode).unwrap().unwrap();
                let first_enc = start.elapsed();
                sizes[0] = first.len();
                let mut dec = StreamDecoder::new(&header, budget).unwrap();
                dec.apply(first, first.len()).unwrap();
                black_box(dec.frame(Preview { max_abs_error: 63 }).unwrap());
                let preview = start.elapsed();
                let mut encoding = first_enc;
                for size in &mut sizes[1..] {
                    let t = Instant::now();
                    let op = enc.next_pass(mode).unwrap().unwrap();
                    encoding += t.elapsed();
                    *size = op.len();
                    dec.apply(op, op.len()).unwrap();
                }
                let full = start.elapsed();
                assert_eq!(dec.frame(Exact), Some(src.as_slice()));
                samples.push([first_enc, preview, encoding, full]);
            }
            let medians = [0, 1, 2, 3].map(|i| {
                samples.sort_by_key(|s| s[i]);
                samples[4][i]
            });
            eprintln!("{mode:?} records {sizes:?}, preview/full bytes {}/{}; median of 9 first encode/preview/total encode/full round trip: {medians:?}", STREAM_HEADER_BYTES + sizes[0], STREAM_HEADER_BYTES + sizes.iter().sum::<usize>());
        }
    }
}
