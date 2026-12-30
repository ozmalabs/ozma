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

#[cfg(test)]
mod tests {
    use super::*;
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
