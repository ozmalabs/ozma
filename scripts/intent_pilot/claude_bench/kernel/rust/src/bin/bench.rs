//! Native workload runner with an exact counting allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::borrow::Cow;
use std::env;
use std::fs;
use std::hint::black_box;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use claude_bench_kernel::truncate_start;

struct CountingAlloc;

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

const MAGIC: &[u8; 8] = b"CBKLWL01";
const OUT_MAGIC: &[u8; 8] = b"CBKLOUT1";

struct Workload {
    repeat: u32,
    cases: Vec<(u32, String, usize)>,
}

fn read_u32(data: &[u8], at: &mut usize) -> Result<u32, String> {
    if *at + 4 > data.len() {
        return Err("truncated workload".into());
    }
    let value = u32::from_le_bytes(data[*at..*at + 4].try_into().unwrap());
    *at += 4;
    Ok(value)
}

fn load(path: &str) -> Result<Workload, String> {
    let data = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
    if data.len() < 16 || &data[0..8] != MAGIC {
        return Err("bad workload magic".into());
    }
    let mut at = 8;
    let repeat = read_u32(&data, &mut at)?;
    let count = read_u32(&data, &mut at)? as usize;
    let mut cases = Vec::with_capacity(count);
    for _ in 0..count {
        let cells = read_u32(&data, &mut at)?;
        let len = read_u32(&data, &mut at)? as usize;
        if at + len > data.len() {
            return Err("truncated case".into());
        }
        let text = std::str::from_utf8(&data[at..at + len])
            .map_err(|e| format!("case is not utf8: {e}"))?
            .to_owned();
        at += len;
        let input_bytes = text.len();
        cases.push((cells, text, input_bytes));
    }
    if at != data.len() {
        return Err("trailing bytes in workload".into());
    }
    Ok(Workload { repeat, cases })
}

fn run_pass(workload: &Workload, collect: bool) -> (u64, u64, u64, u64) {
    let mut borrowed: u64 = 0;
    let mut owned: u64 = 0;
    let mut output_bytes: u64 = 0;
    let mut checksum: u64 = 0xcbf2_9ce4_8422_2325;
    for _ in 0..workload.repeat {
        for (cells, text, _) in &workload.cases {
            let out = truncate_start(text, *cells as usize);
            match &out {
                Cow::Borrowed(_) => borrowed += 1,
                Cow::Owned(_) => owned += 1,
            }
            output_bytes += out.len() as u64;
            if collect {
                checksum ^= out.len() as u64;
                for &byte in out.as_bytes() {
                    checksum ^= byte as u64;
                    checksum = checksum.wrapping_mul(0x100_0000_01b3);
                }
            }
            black_box(&out);
        }
    }
    (borrowed, owned, output_bytes, checksum)
}

fn bench(path: &str, passes: usize) -> Result<(), String> {
    let workload = load(path)?;
    let count = workload.cases.len();
    let ops = count as u64 * workload.repeat as u64;
    // Warm the code and page the inputs before measuring allocations.
    let warmup = run_pass(&workload, false);
    let pass_ns = {
        let mut values = Vec::with_capacity(passes);
        for _ in 0..passes {
            let start = Instant::now();
            let result = run_pass(&workload, false);
            black_box(result.3);
            values.push(start.elapsed().as_nanos() as u64);
        }
        values
    };
    let alloc_start = Instant::now();
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let alloc_result = run_pass(&workload, true);
    let alloc_ns = alloc_start.elapsed().as_nanos() as u64;
    let alloc_count = ALLOC_COUNT.load(Ordering::SeqCst);
    let alloc_bytes = ALLOC_BYTES.load(Ordering::SeqCst);
    let input_bytes: u64 = workload
        .cases
        .iter()
        .map(|(_, _, bytes)| *bytes as u64)
        .sum::<u64>()
        * workload.repeat as u64;
    let pass_json = pass_ns
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");
    println!(
        concat!(
            "{{",
            "\"implementation\":\"rust-generated-cow\",",
            "\"ops\":{}, \"cases\":{}, \"repeat\":{}, \"passes\":{},",
            "\"pass_ns\":[{}],",
            "\"alloc_scope\":\"single full pass; exact global allocator counts\",",
            "\"alloc_count\":{}, \"alloc_bytes\":{},",
            "\"alloc_ns\":{},",
            "\"borrowed\":{}, \"owned\":{}, \"output_bytes\":{}, \"input_bytes\":{},",
            "\"warmup_borrowed\":{}, \"warmup_owned\":{},",
            "\"checksum\":{}",
            "}}"
        ),
        ops,
        count,
        workload.repeat,
        passes,
        pass_json,
        alloc_count,
        alloc_bytes,
        alloc_ns,
        alloc_result.0,
        alloc_result.1,
        alloc_result.2,
        input_bytes,
        warmup.0,
        warmup.1,
        alloc_result.3,
    );
    Ok(())
}

fn dump(path: &str, out_path: &str) -> Result<(), String> {
    let workload = load(path)?;
    let mut out = Vec::with_capacity(workload.cases.len() * 48 + 12);
    out.extend_from_slice(OUT_MAGIC);
    out.extend_from_slice(&(workload.cases.len() as u32).to_le_bytes());
    for (cells, text, _) in &workload.cases {
        let result = truncate_start(text, *cells as usize);
        let bytes = result.as_bytes();
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    fs::write(out_path, out).map_err(|e| format!("write {out_path}: {e}"))?;
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: kernel-bench bench <workload> [passes] | dump <workload> <out>");
        std::process::exit(2);
    }
    let result = match args[0].as_str() {
        "bench" => {
            let passes = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
            bench(&args[1], passes)
        }
        "dump" => dump(&args[1], &args[2]),
        _ => Err("unknown mode".into()),
    };
    if let Err(error) = result {
        let _ = writeln!(std::io::stderr(), "kernel-bench: {error}");
        std::process::exit(2);
    }
}
