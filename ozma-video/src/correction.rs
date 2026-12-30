// SPDX-License-Identifier: AGPL-3.0-only
//! Presentation-only corrections against an identical local codec decode.
//! The caller binds the plane and frame identity and authenticates the packet.

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Shape,
    Invalid,
}

fn shape(len: usize, width: usize) -> Result<(), Error> {
    if !(1..=8192).contains(&width)
        || !len.is_multiple_of(width)
        || !(1..=8192).contains(&(len / width))
    {
        return Err(Error::Shape);
    }
    Ok(())
}

fn put(dst: &mut Vec<u8>, x: usize) {
    dst.extend_from_slice(&(x as u16).to_le_bytes());
}

/// Choose flat runs (tag 0) or repeated rows (tag 1) within a packet budget.
/// Empty means the original decode already meets the requested tolerance.
pub fn encode(
    target: &[u8],
    decoded: &[u8],
    width: usize,
    limit: u8,
    budget: usize,
) -> Result<Option<Vec<u8>>, Error> {
    shape(target.len(), width)?;
    if target.len() != decoded.len() {
        return Err(Error::Shape);
    }
    let mut flat = vec![0];
    let mut rows = vec![1];
    let mut previous = None;
    let mut line = Vec::new();
    let mut last_end = 0;
    let mut changed = false;
    for (y, (src, base)) in target
        .chunks_exact(width)
        .zip(decoded.chunks_exact(width))
        .enumerate()
    {
        line.clear();
        let mut x = 0;
        while x < width {
            if src[x].abs_diff(base[x]) <= limit {
                x += 1;
                continue;
            }
            changed = true;
            let start = x;
            let value = src[x];
            while x < width && src[x] == value && value.abs_diff(base[x]) > limit {
                x += 1;
            }
            let len = x - start;
            let offset = y * width + start;
            if flat.len() <= budget {
                let n = flat.len();
                let old = if n > 1 {
                    usize::from(u16::from_le_bytes([flat[n - 3], flat[n - 2]]))
                } else {
                    0
                };
                if old > 0 && last_end == offset && flat[n - 1] == value && old + len <= 65535 {
                    flat[n - 3..n - 1].copy_from_slice(&((old + len) as u16).to_le_bytes());
                } else {
                    flat.extend_from_slice(&(offset as u32).to_le_bytes());
                    put(&mut flat, len);
                    flat.push(value);
                }
                last_end = offset + len;
            }
            put(&mut line, start);
            put(&mut line, len);
            line.push(value);
        }
        if line.is_empty() {
            previous = None;
            continue;
        }
        if rows.len() <= budget {
            if let Some(pos) = previous.filter(|&pos| rows[pos + 6..] == line) {
                let repeats = u16::from_le_bytes([rows[pos + 2], rows[pos + 3]]) + 1;
                rows[pos + 2..pos + 4].copy_from_slice(&repeats.to_le_bytes());
            } else {
                previous = Some(rows.len());
                put(&mut rows, y);
                put(&mut rows, 1);
                put(&mut rows, line.len() / 5);
                rows.extend_from_slice(&line);
            }
        }
        if flat.len().min(rows.len()) > budget {
            return Ok(None);
        }
    }
    Ok(Some(if !changed {
        Vec::new()
    } else if rows.len() < flat.len() {
        rows
    } else {
        flat
    }))
}

fn get(data: &mut &[u8]) -> Result<usize, Error> {
    let [a, b, rest @ ..] = *data else {
        return Err(Error::Invalid);
    };
    *data = rest;
    Ok(u16::from_le_bytes([*a, *b]) as usize)
}

fn walk(
    mut data: &[u8],
    width: usize,
    size: usize,
    mut fill: impl FnMut(usize, usize, u8),
) -> Result<(), Error> {
    let Some((&tag, body)) = data.split_first() else {
        return Ok(());
    };
    if body.is_empty() {
        return Err(Error::Invalid);
    }
    data = body;
    let mut end = 0;
    match tag {
        0 => {
            let (runs, tail) = data.as_chunks::<7>();
            if !tail.is_empty() {
                return Err(Error::Invalid);
            }
            for &[a, b, c, d, e, f, v] in runs {
                let offset = u32::from_le_bytes([a, b, c, d]) as usize;
                let len = u16::from_le_bytes([e, f]) as usize;
                if offset < end || offset >= size || len == 0 || len > size - offset {
                    return Err(Error::Invalid);
                }
                end = offset + len;
                fill(offset, end, v);
            }
        }
        1 => {
            while !data.is_empty() {
                let y = get(&mut data)?;
                let height = get(&mut data)?;
                let count = get(&mut data)?;
                if y < end
                    || height == 0
                    || y + height > size / width
                    || count == 0
                    || count > width
                {
                    return Err(Error::Invalid);
                }
                end = y + height;
                let mut right = 0;
                for _ in 0..count {
                    let x = get(&mut data)?;
                    let len = get(&mut data)?;
                    let (&v, rest) = data.split_first().ok_or(Error::Invalid)?;
                    data = rest;
                    if x < right || len == 0 || x + len > width {
                        return Err(Error::Invalid);
                    }
                    right = x + len;
                    for row in y..end {
                        fill(row * width + x, row * width + right, v);
                    }
                }
            }
        }
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

/// Validate every record before modifying the presentation plane.
pub fn apply(out: &mut [u8], width: usize, packet: &[u8]) -> Result<(), Error> {
    shape(out.len(), width)?;
    walk(packet, width, out.len(), |_, _, _| {})?;
    walk(packet, width, out.len(), |start, end, value| {
        out[start..end].fill(value)
    })
}

fn i420_widths([y, u, v]: [usize; 3], width: usize) -> Result<[usize; 3], Error> {
    shape(y, width)?;
    if !width.is_multiple_of(2) || !(y / width).is_multiple_of(2) || u != y / 4 || v != u {
        return Err(Error::Shape);
    }
    Ok([width, width / 2, width / 2])
}

/// Encode tightly packed Y, U, V planes, each prefixed by its little-endian
/// u32 payload length. The budget includes all three prefixes, even for empty planes.
pub fn encode_i420(
    target: [&[u8]; 3],
    decoded: [&[u8]; 3],
    width: usize,
    limits: [u8; 3],
    budget: usize,
) -> Result<Option<Vec<u8>>, Error> {
    let sizes = target.map(<[u8]>::len);
    let widths = i420_widths(sizes, width)?;
    if decoded.map(<[u8]>::len) != sizes {
        return Err(Error::Shape);
    }
    let Some(mut remaining) = budget.checked_sub(3 * size_of::<u32>()) else {
        return Ok(None);
    };
    let mut packet = Vec::new();
    for i in 0..3 {
        let Some(plane) = encode(target[i], decoded[i], widths[i], limits[i], remaining)? else {
            return Ok(None);
        };
        remaining -= plane.len();
        // Even one flat run per pixel at 8192 x 8192 fits in u32.
        packet.extend_from_slice(&(plane.len() as u32).to_le_bytes());
        packet.extend_from_slice(&plane);
    }
    Ok(Some(packet))
}

/// Validate the entire I420 packet before modifying any presentation plane.
pub fn apply_i420(out: [&mut [u8]; 3], width: usize, mut packet: &[u8]) -> Result<(), Error> {
    let widths = i420_widths(out.each_ref().map(|p| p.len()), width)?;
    let mut planes = [&[][..]; 3];
    for i in 0..3 {
        let (prefix, body) = packet.split_first_chunk::<4>().ok_or(Error::Invalid)?;
        let len = u32::from_le_bytes(*prefix) as usize;
        (planes[i], packet) = body.split_at_checked(len).ok_or(Error::Invalid)?;
        walk(planes[i], widths[i], out[i].len(), |_, _, _| {})?;
    }
    if !packet.is_empty() {
        return Err(Error::Invalid);
    }
    for i in 0..3 {
        walk(planes[i], widths[i], out[i].len(), |start, end, value| {
            out[i][start..end].fill(value)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn i420_roundtrip_and_budget() {
        let target: [&[u8]; 3] = [&[7; 8], &[2; 2], &[3; 2]];
        let base: [&[u8]; 3] = [&[0; 8], &[0; 2], &[0; 2]];
        let limits = [0, 2, 1];
        assert_eq!(encode_i420(target, base, 4, limits, 27), Ok(None));
        let packet = encode_i420(target, base, 4, limits, 28).unwrap().unwrap();
        assert_eq!(packet.len(), 28);
        let mut out = base.map(<[u8]>::to_vec);
        apply_i420(out.each_mut().map(Vec::as_mut_slice), 4, &packet).unwrap();
        assert_eq!(out, [vec![7; 8], vec![0; 2], vec![3; 2]]);
        assert_eq!(encode_i420(base, base, 4, limits, 11), Ok(None));
        assert_eq!(
            encode_i420(base, base, 4, limits, 12),
            Ok(Some(vec![0; 12]))
        );
    }

    #[test]
    fn i420_invalid_last_plane_is_atomic() {
        let target: [&[u8]; 3] = [&[1; 4], &[2], &[3]];
        let base: [&[u8]; 3] = [&[0; 4], &[0], &[0]];
        let mut packet = encode_i420(target, base, 2, [0; 3], 36).unwrap().unwrap();
        let check = |bad: &[u8]| {
            let mut out = base.map(<[u8]>::to_vec);
            assert_eq!(
                apply_i420(out.each_mut().map(Vec::as_mut_slice), 2, bad),
                Err(Error::Invalid)
            );
            assert_eq!(out.each_ref().map(Vec::as_slice), base);
        };
        for n in 0..packet.len() {
            check(&packet[..n]);
        }
        packet.push(0);
        check(&packet);
        packet.pop();
        packet[33] = 0; // Zero-length V run, framing intact.
        check(&packet);
    }

    #[test]
    fn i420_dimensions() {
        for (width, sizes) in [
            (0, [4, 1, 1]),
            (3, [12, 3, 3]),
            (4, [12, 3, 3]),
            (4, [8, 1, 2]),
            (4, [8, 2, 3]),
            (8194, [16388, 4097, 4097]),
        ] {
            let mut buffers = sizes.map(|n| vec![0; n]);
            let planes = buffers.each_ref().map(Vec::as_slice);
            assert_eq!(
                encode_i420(planes, planes, width, [0; 3], 0),
                Err(Error::Shape)
            );
            assert_eq!(
                apply_i420(buffers.each_mut().map(Vec::as_mut_slice), width, &[0; 12]),
                Err(Error::Shape)
            );
        }
        assert_eq!(
            encode_i420([&[0; 4], &[0], &[0]], [&[0; 4], &[0], &[]], 2, [0; 3], 0),
            Err(Error::Shape)
        );
    }
    #[test]
    fn repeated_rows_and_atomic_failure() {
        let target = [0, 9, 9, 1].repeat(1080);
        let mut base = vec![0; target.len()];
        let packet = encode(&target, &base, 4, 1, 12).unwrap().unwrap();
        assert_eq!((packet[0], packet.len()), (1, 12));
        assert_eq!(encode(&target, &base, 4, 1, 11), Ok(None));
        for bad in [
            &packet[..11],
            &[&packet[..], &packet[1..]].concat(),
            &[0, 0, 0, 0, 0, 1, 0, 9, 0, 0, 0, 0, 1, 0, 8],
            &[2, 0],
        ] {
            assert_eq!(apply(&mut base, 4, bad), Err(Error::Invalid));
            assert!(base.iter().all(|&x| x == 0));
        }
        apply(&mut base, 4, &packet).unwrap();
        assert_eq!(base, [0, 9, 9, 0].repeat(1080));
    }
    #[test]
    fn varied_planes_and_limits() {
        for width in [1, 17, 256, 1920] {
            let n = width * 67;
            let target: Vec<u8> = (0..n).map(|i| (i * 31 + i / 17) as u8).collect();
            for limit in [0, 1, 12, 254, 255] {
                let mut base = vec![55; n];
                let packet = encode(&target, &base, width, limit, n * 7 + 1)
                    .unwrap()
                    .unwrap();
                apply(&mut base, width, &packet).unwrap();
                assert!(base
                    .iter()
                    .zip(&target)
                    .all(|(a, b)| a.abs_diff(*b) <= limit));
            }
        }
        let mut base = vec![0; 131072];
        let target = vec![42; base.len()];
        let p = encode(&target, &base, 1024, 0, 100).unwrap().unwrap();
        apply(&mut base, 1024, &p).unwrap();
        assert_eq!(base, target);
        assert_eq!(encode(&[1], &[0], 1, 0, 8).unwrap().unwrap()[0], 0);
    }
}
