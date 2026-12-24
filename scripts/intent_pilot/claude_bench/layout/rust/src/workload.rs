//! Deterministic UTF-16 workloads shared by the native and Bun runners.
//!
//! Inputs are stored as raw UTF-16 code units so lone surrogates and reversed
//! surrogate orders survive the file boundary without UTF-8 conversion.

use std::fs;
use std::io;
use std::path::Path;

pub const MAGIC: &[u8; 8] = b"CBLAYWL1";
pub const SEED: u64 = 0x1a70_0c7e;
pub const BENCH_CASES: usize = 512;
pub const BENCH_REPEAT: u32 = 128;

pub struct Workload {
    pub repeat: u32,
    pub cases: Vec<Vec<u16>>,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn push_char(out: &mut Vec<u16>, ch: char) {
    let mut buffer = [0u16; 2];
    out.extend_from_slice(ch.encode_utf16(&mut buffer));
}

pub fn fixed_cases() -> Vec<Vec<u16>> {
    let mut cases = Vec::new();
    let raw: &[&[u16]] = &[
        &[],
        &[0x0061],
        &[0x0061, 0x0062, 0x0063],
        &[0x0063, 0x0061, 0x0066, 0x00e9],
        &[0x0065, 0x0301],
        &[0x0300],
        &[0x02ff],
        &[0x0300, 0x036f],
        &[0x200b, 0xfe0f, 0x20d0],
        &[0x65e5, 0x672c, 0x8a9e],
        &[0xd83d, 0xde00],
        &[0xd83d, 0xdc00],
        &[0xd800],
        &[0xdc00],
        &[0xd800, 0x0041],
        &[0xdc00, 0xd800],
        &[0xd800, 0xd800, 0xde00],
        &[0xd83d, 0xde00, 0x0301, 0x200b, 0x6f22],
        &[0xd800, 0x0301],
        &[0x0041, 0x0301, 0x0301, 0x0301, 0x0042],
        &[
            0xd83c, 0xdf00, 0xd83d, 0xde4f, 0xd83e, 0xdd00, 0xd83e, 0xddff,
        ],
        &[0xff00, 0xff60, 0xffe0, 0xffe6],
        &[0xd7a3, 0xd7a4],
        &[0xdbff, 0xdfff],
    ];
    for units in raw {
        cases.push(units.to_vec());
    }
    let mut long = Vec::new();
    for _ in 0..180 {
        push_char(&mut long, 'x');
    }
    cases.push(long);
    let mut padded = String::from("+  const value = items[42];");
    for _ in 0..40 {
        padded.push('\u{0301}');
    }
    cases.push(padded.encode_utf16().collect());
    cases
}

/// 512 deterministic benchmark cases mixing ASCII, combining marks, wide
/// text, valid emoji pairs, lone surrogates and reversed surrogate orders.
pub fn bench_cases() -> Vec<Vec<u16>> {
    let mut rng = Rng(SEED);
    let mut cases = fixed_cases();
    let alphabet: &[&[u16]] = &[
        &[0x0061],
        &[0x0062],
        &[0x0063],
        &[0x0020],
        &[0x002f],
        &[0x00e9],
        &[0x0301],
        &[0x200b],
        &[0xfe0f],
        &[0x65e5],
        &[0x6f22],
        &[0x1100],
        &[0xd83c, 0xdf00, 0xd83d, 0xde4f],
        &[0xd83d, 0xde00],
        &[0xd800],
        &[0xdc00],
        &[0xd800, 0x0041],
        &[0xff01],
    ];
    while cases.len() < BENCH_CASES {
        let len = rng.below(80);
        let mut units = Vec::with_capacity(len * 2);
        for _ in 0..len {
            let choice = rng.below(alphabet.len());
            units.extend_from_slice(alphabet[choice]);
        }
        cases.push(units);
    }
    cases.truncate(BENCH_CASES);
    cases
}

/// Every Unicode code point 0..=0x10FFFF plus mixed lone-surrogate strings.
/// Surrogates are represented as single UTF-16 code units, matching lone
/// surrogates in JavaScript strings.
pub fn exhaustive_cases() -> Vec<Vec<u16>> {
    let mut cases = Vec::with_capacity(0x110000 + fixed_cases().len());
    for point in 0..=0x10ffffu32 {
        if (0xd800..=0xdfff).contains(&point) {
            cases.push(vec![point as u16]);
        } else if let Some(ch) = char::from_u32(point) {
            let mut buffer = [0u16; 2];
            cases.push(ch.encode_utf16(&mut buffer).to_vec());
        } else {
            unreachable!("non-surrogate scalar must decode");
        }
    }
    cases.extend(fixed_cases());
    cases
}

pub fn write_workload(path: &Path, cases: &[Vec<u16>], repeat: u32) -> io::Result<()> {
    let mut out = Vec::with_capacity(16 + cases.iter().map(|c| 4 + c.len() * 2).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&repeat.to_le_bytes());
    out.extend_from_slice(&(cases.len() as u32).to_le_bytes());
    for units in cases {
        out.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for &unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    fs::write(path, out)
}

fn read_u32(data: &[u8], at: &mut usize) -> Result<u32, String> {
    if *at + 4 > data.len() {
        return Err("truncated workload".into());
    }
    let value = u32::from_le_bytes(data[*at..*at + 4].try_into().unwrap());
    *at += 4;
    Ok(value)
}

pub fn load_workload(path: &Path) -> Result<Workload, String> {
    let data = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if data.len() < 16 || &data[0..8] != MAGIC {
        return Err("bad workload magic".into());
    }
    let mut at = 8;
    let repeat = read_u32(&data, &mut at)?;
    let count = read_u32(&data, &mut at)? as usize;
    let mut cases = Vec::with_capacity(count);
    for _ in 0..count {
        let units = read_u32(&data, &mut at)? as usize;
        let bytes = units
            .checked_mul(2)
            .ok_or_else(|| "case length overflow".to_string())?;
        if at + bytes > data.len() {
            return Err("truncated case body".into());
        }
        let mut case = Vec::with_capacity(units);
        for index in 0..units {
            let offset = at + index * 2;
            case.push(u16::from_le_bytes([data[offset], data[offset + 1]]));
        }
        at += bytes;
        cases.push(case);
    }
    if at != data.len() {
        return Err("trailing bytes in workload".into());
    }
    Ok(Workload { repeat, cases })
}

pub fn write_u32_le(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub fn read_u32_le(data: &[u8], at: &mut usize) -> Result<u32, String> {
    read_u32(data, at)
}
