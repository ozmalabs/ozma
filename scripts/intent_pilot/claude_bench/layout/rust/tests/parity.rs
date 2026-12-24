//! Differential tests for the generated UTF-16 width helpers.

use claude_bench_layout::{
    cell_width, charged_width, workload::exhaustive_cases, FIRST_WIDE_POINT, WIDE_RANGES,
    ZERO_WIDTH_RANGES,
};

/// Independent translation of the reviewed TypeScript `for...of` loop using
/// JavaScript UTF-16 iterator semantics, including lone surrogates.
fn oracle_units(units: &[u16]) -> (usize, usize) {
    let mut cell = 0usize;
    let mut charged = 0usize;
    let mut at = 0usize;
    while at < units.len() {
        let first = units[at] as u32;
        let (point, step) = if (0xd800..=0xdbff).contains(&first)
            && at + 1 < units.len()
            && (0xdc00..=0xdfff).contains(&(units[at + 1] as u32))
        {
            let low = units[at + 1] as u32;
            (0x10000 + ((first - 0xd800) << 10) + (low - 0xdc00), 2)
        } else {
            (first, 1)
        };
        at += step;
        let in_zero = ZERO_WIDTH_RANGES
            .iter()
            .any(|&(low, high)| point >= low && point <= high);
        let in_wide = WIDE_RANGES
            .iter()
            .any(|&(low, high)| point >= low && point <= high);
        let width = if point < FIRST_WIDE_POINT {
            1
        } else if in_zero {
            0
        } else if in_wide {
            2
        } else {
            1
        };
        cell += width;
        charged += width.max(1);
    }
    (cell, charged)
}

fn check(units: &[u16]) {
    let (cell, charged) = oracle_units(units);
    assert_eq!(cell_width(units), cell, "cell_width {units:04x?}");
    assert_eq!(charged_width(units), charged, "charged_width {units:04x?}");
}

#[test]
fn lone_surrogates_and_pairs_follow_js_iteration() {
    let cases: &[&[u16]] = &[
        &[],
        &[0xd800],
        &[0xdbff],
        &[0xdc00],
        &[0xdfff],
        &[0xd800, 0x0041],
        &[0xdc00, 0xd800],
        &[0xd83d, 0xde00],
        &[0xd800, 0xd800, 0xde00],
        &[0xd800, 0x0301],
        &[0x0041, 0x0301],
        &[0x0301],
        &[0x200b],
        &[0x02ff],
        &[0x0300],
        &[0xd83d, 0xde00],
        &[0x1100, 0x115f, 0x1160],
    ];
    for case in cases {
        check(case);
    }
    assert_eq!(cell_width(&[0xd800]), 1);
    assert_eq!(charged_width(&[0xd800]), 1);
    assert_eq!(cell_width(&[0x0301]), 0);
    assert_eq!(charged_width(&[0x0301]), 1);
    assert_eq!(cell_width(&[0xd800, 0x0301]), 1);
    assert_eq!(charged_width(&[0xd800, 0x0301]), 2);
    assert_eq!(cell_width(&[0xd83d, 0xde00]), 2);
    assert_eq!(cell_width(&[0xd800, 0xd83d, 0xde00]), 3);
}

#[test]
fn every_single_utf16_code_unit() {
    for unit in 0..=0xffffu16 {
        check(&[unit]);
    }
}

#[test]
fn every_code_point_and_lone_surrogate() {
    for case in exhaustive_cases() {
        check(&case);
    }
}

#[test]
fn random_update_sequences_including_surrogates() {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..5000 {
        let len = (next() % 48) as usize;
        let mut units = Vec::with_capacity(len);
        for _ in 0..len {
            let pick = next() % 16;
            let unit = match pick {
                0 => 0x0300 + (next() % 0x70) as u16,
                1 => 0x200b + (next() % 5) as u16,
                2 => 0xfe00 + (next() % 16) as u16,
                3 => 0x20d0 + (next() % 0x30) as u16,
                4 => 0x4e00 + (next() % 0x5200) as u16,
                5 => 0xd800 + (next() % 0x400) as u16,
                6 => 0xdc00 + (next() % 0x400) as u16,
                7 => (next() % 0x80) as u16,
                _ => (next() % 0x10000) as u16,
            };
            units.push(unit);
        }
        check(&units);
    }
}

#[test]
fn range_boundaries_and_mixed_text() {
    let mut units = Vec::new();
    let mut push = |point: u32| {
        if let Some(ch) = char::from_u32(point) {
            let mut buffer = [0u16; 2];
            units.extend_from_slice(ch.encode_utf16(&mut buffer));
        } else {
            units.push(point as u16);
        }
    };
    for point in [
        FIRST_WIDE_POINT - 1,
        FIRST_WIDE_POINT,
        FIRST_WIDE_POINT + 1,
        0x036f,
        0x0370,
        0x200b,
        0x200f,
        0x2010,
        0x20d0,
        0x20ff,
        0x2100,
        0xfe00,
        0xfe0f,
        0xfe10,
        0x1100,
        0x115f,
        0x1160,
        0x1f300,
        0x1f64f,
        0x1f650,
        0x1f900,
        0x1f9ff,
        0x1fa00,
        0x20000,
        0x3fffd,
        0x3fffe,
        0x10ffff,
    ] {
        push(point);
    }
    check(&units);
}
