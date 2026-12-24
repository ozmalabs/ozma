//! Deterministic terminal cell-width model and row clipping.
//! Same Unicode range DATA as ../channel/src/shared/width.mjs; pure code, no OS APIs.
use crate::width_data::{WIDE_RANGES, ZERO_RANGES};

#[inline]
fn in_ranges(ranges: &[u32], cp: u32) -> bool {
    let mut lo: isize = 0;
    let mut hi: isize = (ranges.len() / 2) as isize - 1;
    while lo <= hi {
        let mid = ((lo + hi) >> 1) as usize;
        let a = ranges[mid * 2];
        let b = ranges[mid * 2 + 1];
        if cp < a {
            hi = mid as isize - 1;
        } else if cp > b {
            lo = mid as isize + 1;
        } else {
            return true;
        }
    }
    false
}

#[inline]
pub fn code_point_width(cp: u32) -> u32 {
    if in_ranges(ZERO_RANGES, cp) {
        0
    } else if in_ranges(WIDE_RANGES, cp) {
        2
    } else {
        1
    }
}

#[inline]
pub fn char_width(ch: char) -> u32 {
    code_point_width(ch as u32)
}

pub fn display_width(s: &str) -> u32 {
    s.chars().map(char_width).sum()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClippedRow {
    pub text: String,
    pub clipped: bool,
    pub cells: u32,
}

/// Clip a row to `cols` cells; overflow becomes a trailing '…' (one cell reserved).
/// Equivalent to clipRow() in width.mjs / refCut() in reference.mjs.
pub fn clip_row(row: &str, cols: u32) -> ClippedRow {
    let mut w = 0u32;
    for ch in row.chars() {
        w += char_width(ch);
        if w > cols {
            let limit = cols.saturating_sub(1);
            let mut kept = String::new();
            let mut used = 0u32;
            for c in row.chars() {
                let cw = char_width(c);
                if used + cw > limit {
                    break;
                }
                kept.push(c);
                used += cw;
            }
            kept.push('…');
            return ClippedRow {
                text: kept,
                clipped: true,
                cells: used + 1,
            };
        }
    }
    ClippedRow {
        text: row.to_string(),
        clipped: false,
        cells: w,
    }
}
