//! Differential matching, timing and acquisition harness for the generated
//! layout width helpers.
//!
//! Native Rust reads raw UTF-16LE workloads and calls the borrowed `&[u16]`
//! helpers directly.  The oracle runs the unmodified pinned TypeScript modules
//! in Bun.  Dumps are compared byte-for-byte, including every Unicode code
//! point and lone surrogates.

use std::alloc::{GlobalAlloc, Layout, System};
use std::env;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use claude_bench_layout::workload::{
    bench_cases, exhaustive_cases, fixed_cases, load_workload, read_u32_le, write_u32_le,
    write_workload, Workload, BENCH_REPEAT,
};
use claude_bench_layout::{cell_width, charged_width};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const DEFAULT_BUN: &str = "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun";
const DEFAULT_SOURCE: &str = "/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout";
const REVISION: &str = "c0b4966359f4063b7c3fbf190e8fa3aa31c10c60";
const OUT_MAGIC: &[u8; 8] = b"CBLAYOT1";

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

const TS_BENCH: &str = r#"
import fs from 'node:fs'
const jsc = require('bun:jsc')
const MAGIC = 'CBLAYWL1'
const OUT_MAGIC = 'CBLAYOT1'
const sourceRoot = process.env.LAYOUT_SOURCE
if (!sourceRoot) throw new Error('missing LAYOUT_SOURCE')
const importStart = performance.now()
const { cellWidth } = await import(`${sourceRoot}/cell-width/cell-width.ts`)
const { chargedWidth } = await import(`${sourceRoot}/charged-width/charged-width.ts`)
const moduleImportMs = performance.now() - importStart

function loadWorkload(path) {
  const start = performance.now()
  const data = fs.readFileSync(path)
  if (data.length < 16 || data.subarray(0, 8).toString('latin1') !== MAGIC) {
    throw new Error('bad workload magic')
  }
  const repeat = data.readUInt32LE(8)
  const count = data.readUInt32LE(12)
  const texts = new Array(count)
  let at = 16
  for (let i = 0; i < count; i++) {
    if (at + 4 > data.length) throw new Error('truncated case header')
    const units = data.readUInt32LE(at)
    at += 4
    const bytes = units * 2
    if (at + bytes > data.length) throw new Error('truncated case body')
    let text = ''
    if (units === 1) {
      text = String.fromCharCode(data.readUInt16LE(at))
    } else if (units === 2) {
      text = String.fromCharCode(data.readUInt16LE(at), data.readUInt16LE(at + 2))
    } else if (units > 0) {
      const chunk = 4096
      for (let j = 0; j < units; j += chunk) {
        const n = Math.min(chunk, units - j)
        const chars = new Array(n)
        for (let k = 0; k < n; k++) chars[k] = data.readUInt16LE(at + (j + k) * 2)
        text += String.fromCharCode.apply(null, chars)
      }
    }
    texts[i] = text
    at += bytes
  }
  if (at !== data.length) throw new Error('trailing bytes in workload')
  return { repeat, count, texts, loadMs: performance.now() - start }
}

const mode = Bun.argv[2]
const workloadPath = Bun.argv[3]
const workload = loadWorkload(workloadPath)
const { repeat, count, texts, loadMs } = workload
const ops = count * repeat

function dump(outPath) {
  const data = Buffer.allocUnsafe(12 + count * 8)
  data.write(OUT_MAGIC, 0, 'latin1')
  data.writeUInt32LE(count, 8)
  let off = 12
  for (let i = 0; i < count; i++) {
    const text = texts[i]
    data.writeUInt32LE(cellWidth(text), off)
    data.writeUInt32LE(chargedWidth(text), off + 4)
    off += 8
  }
  fs.writeFileSync(outPath, data)
}

function runPass() {
  let sink = 0
  const start = performance.now()
  for (let r = 0; r < repeat; r++) {
    for (let i = 0; i < count; i++) {
      const text = texts[i]
      const cell = cellWidth(text)
      const charged = chargedWidth(text)
      sink = (sink + cell + charged) | 0
    }
  }
  const ns = (performance.now() - start) * 1e6
  return { ns, sink }
}

function bench(passes) {
  let warmSink = 0
  for (let i = 0, n = Math.min(20000, ops); n > 0; i = (i + 1) % count, n--) {
    warmSink += cellWidth(texts[i]) + chargedWidth(texts[i])
  }
  const passNs = []
  let last = { ns: 0, sink: 0 }
  for (let p = 0; p < passes; p++) {
    const result = runPass()
    passNs.push(result.ns)
    last = result
  }
  jsc.gcAndSweep()
  const before = jsc.heapStats()
  const allocPass = runPass()
  const after = jsc.heapStats()
  console.log(JSON.stringify({
    implementation: 'bun-original-ts',
    runtime: Bun.version,
    source: sourceRoot,
    ops,
    cases: count,
    repeat,
    passes,
    pass_ns: passNs,
    module_import_ms: moduleImportMs,
    workload_load_ms: loadMs,
    alloc_scope: 'single full pass after warmup; bun:jsc heapStats mimalloc counters and JSC heap size',
    malloc_count: after.mimalloc.malloc_count - before.mimalloc.malloc_count,
    malloc_requested_bytes: after.mimalloc.malloc_requested - before.mimalloc.malloc_requested,
    jsc_heap_growth_bytes: after.heapSize - before.heapSize,
    object_count_growth: after.objectCount - before.objectCount,
    sink: allocPass.sink,
    timing_sink: last.sink,
    warmup_sink: warmSink,
  }))
}

if (mode === 'dump') {
  dump(Bun.argv[4])
} else if (mode === 'bench') {
  bench(Number(Bun.argv[4] ?? 5))
} else {
  console.error('usage: bun bench.ts dump <workload> <out> | bench <workload> [passes]')
  process.exit(2)
}
"#;

fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let data = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    Ok(sha256_bytes(&data))
}

fn dump_output(workload: &Workload, out_path: &Path) -> Result<String, String> {
    let mut out = Vec::with_capacity(12 + workload.cases.len() * 8);
    out.extend_from_slice(OUT_MAGIC);
    write_u32_le(&mut out, workload.cases.len() as u32);
    for units in &workload.cases {
        let cell = cell_width(units);
        let charged = charged_width(units);
        write_u32_le(&mut out, cell as u32);
        write_u32_le(&mut out, charged as u32);
    }
    fs::write(out_path, &out).map_err(|error| format!("write {}: {error}", out_path.display()))?;
    Ok(sha256_bytes(&out))
}

fn dump_entries(data: &[u8]) -> Result<Vec<(u32, u32)>, String> {
    if data.len() < 12 || &data[0..8] != OUT_MAGIC {
        return Err("bad output magic".into());
    }
    let mut at = 8;
    let count = read_u32_le(data, &mut at)? as usize;
    if data.len() != 12 + count * 8 {
        return Err("bad output length".into());
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let cell = read_u32_le(data, &mut at)?;
        let charged = read_u32_le(data, &mut at)?;
        entries.push((cell, charged));
    }
    Ok(entries)
}

fn compare_dumps(
    label: &str,
    cases: &[Vec<u16>],
    rust_path: &Path,
    bun_path: &Path,
) -> Result<(String, String, usize), String> {
    let rust_bytes =
        fs::read(rust_path).map_err(|error| format!("read {}: {error}", rust_path.display()))?;
    let bun_bytes =
        fs::read(bun_path).map_err(|error| format!("read {}: {error}", bun_path.display()))?;
    let rust_sha = sha256_bytes(&rust_bytes);
    let bun_sha = sha256_bytes(&bun_bytes);
    if rust_bytes != bun_bytes {
        let rust_entries = dump_entries(&rust_bytes)?;
        let bun_entries = dump_entries(&bun_bytes)?;
        for (index, (left, right)) in rust_entries.iter().zip(bun_entries.iter()).enumerate() {
            if left != right {
                return Err(format!(
                    "{label} mismatch at case {index}: units={:04x?} rust={left:?} bun={right:?}",
                    cases.get(index)
                ));
            }
        }
        return Err(format!("{label} dump bytes differ (length/content)"));
    }
    Ok((rust_sha, bun_sha, cases.len()))
}

fn run_pass(workload: &Workload) -> (u64, u64) {
    let mut sink = 0i64;
    for _ in 0..workload.repeat {
        for units in &workload.cases {
            let cell = cell_width(units) as i64;
            let charged = charged_width(units) as i64;
            sink = sink.wrapping_add(cell).wrapping_add(charged);
        }
    }
    (
        sink as u64,
        workload.cases.len() as u64 * workload.repeat as u64,
    )
}

fn bench_native(path: &Path, passes: usize) -> Result<(), String> {
    let load_start = Instant::now();
    let workload = load_workload(path)?;
    let load_ns = load_start.elapsed().as_nanos() as u64;
    let ops = workload.cases.len() as u64 * workload.repeat as u64;
    let warmup_start = Instant::now();
    let warmup_ops = ops.min(20_000);
    let mut warmup_sink = 0i64;
    for step in 0..warmup_ops {
        let units = &workload.cases[step as usize % workload.cases.len()];
        warmup_sink = warmup_sink
            .wrapping_add(cell_width(units) as i64)
            .wrapping_add(charged_width(units) as i64);
    }
    let warmup_ns = warmup_start.elapsed().as_nanos() as u64;
    let mut pass_ns = Vec::with_capacity(passes);
    let mut timing_sink = 0u64;
    for _ in 0..passes {
        let start = Instant::now();
        let (sink, _) = run_pass(&workload);
        pass_ns.push(start.elapsed().as_nanos() as u64);
        timing_sink = sink;
        black_box(sink);
    }
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    let alloc_start = Instant::now();
    let (sink, _) = run_pass(&workload);
    let alloc_ns = alloc_start.elapsed().as_nanos() as u64;
    let alloc_count = ALLOC_COUNT.load(Ordering::SeqCst);
    let alloc_bytes = ALLOC_BYTES.load(Ordering::SeqCst);
    black_box(sink);
    println!(
        "{}",
        json!({
            "implementation": "rust-generated-borrowed-utf16",
            "ops": ops,
            "cases": workload.cases.len(),
            "repeat": workload.repeat,
            "passes": passes,
            "pass_ns": pass_ns,
            "alloc_scope": "single full pass; exact global allocator counts",
            "alloc_count": alloc_count,
            "alloc_bytes": alloc_bytes,
            "alloc_ns": alloc_ns,
            "workload_load_ns": load_ns,
            "warmup_ns": warmup_ns,
            "warmup_sink": warmup_sink as u64,
            "sink": sink,
            "timing_sink": timing_sink,
        })
    );
    Ok(())
}

fn run_command(command: &[String], envs: &[(&str, String)]) -> Result<(String, f64), String> {
    let start = Instant::now();
    let mut process = Command::new(&command[0]);
    process.args(&command[1..]);
    for (key, value) in envs {
        process.env(key, value);
    }
    let output = process
        .output()
        .map_err(|error| format!("spawn {}: {error}", command.join(" ")))?;
    let wall = start.elapsed().as_secs_f64();
    if !output.status.success() {
        return Err(format!(
            "command failed ({}): {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            command.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|error| format!("non-UTF-8 stdout from {}: {error}", command.join(" ")))?;
    Ok((text, wall))
}

fn parse_last_json(text: &str, label: &str) -> Result<Value, String> {
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| format!("no JSON output from {label}"))?;
    serde_json::from_str(line).map_err(|error| format!("bad JSON from {label}: {error}"))
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap());
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

fn tool_version(command: &[&str]) -> String {
    Command::new(command[0])
        .args(&command[1..])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_else(|| "unavailable".to_string())
}

fn temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = Path::new("/tmp/opencode").join(format!("{prefix}-{}-{nanos}", process::id()));
    fs::create_dir_all(&dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    Ok(dir)
}

fn qualify(bun: &Path, source: &Path, passes: usize, output: &Path) -> Result<(), String> {
    if !bun.is_file() {
        return Err(format!("Bun binary not found: {}", bun.display()));
    }
    if !source.is_dir() {
        return Err(format!(
            "source layout directory not found: {}",
            source.display()
        ));
    }
    let exe = env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "binary has no parent".to_string())?;
    let generator = exe_dir.join("layout-generate");
    if !generator.is_file() {
        return Err(format!(
            "layout-generate binary not found next to {}; build all bins first",
            exe.display()
        ));
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let layout_dir = manifest
        .parent()
        .ok_or_else(|| "bad manifest dir".to_string())?;
    let repo = source
        .ancestors()
        .nth(5)
        .ok_or_else(|| "source path is not under a repo".to_string())?;
    let head = tool_version(&[
        "git",
        "-C",
        &repo.display().to_string(),
        "rev-parse",
        "HEAD",
    ]);
    if head != REVISION {
        return Err(format!(
            "upstream revision mismatch: git HEAD {head:?}, expected {REVISION}"
        ));
    }
    let tmp = temp_dir("claude-bench-layout")?;
    let result = (|| -> Result<(), String> {
        let ts_script = tmp.join("bench.ts");
        fs::write(&ts_script, TS_BENCH)
            .map_err(|error| format!("write {}: {error}", ts_script.display()))?;
        let bun_s = bun.display().to_string();
        let source_s = source.display().to_string();
        let ts_s = ts_script.display().to_string();

        // Exhaustive differential over all code points and lone surrogates.
        let exhaustive = exhaustive_cases();
        let exhaustive_path = tmp.join("exhaustive.wl");
        write_workload(&exhaustive_path, &exhaustive, 1)
            .map_err(|error| format!("write exhaustive workload: {error}"))?;
        let exhaustive_wl_sha = sha256_file(&exhaustive_path)?;
        let rust_exhaustive = tmp.join("rust-exhaustive.out");
        let bun_exhaustive = tmp.join("bun-exhaustive.out");
        run_command(
            &[
                exe.display().to_string(),
                "dump".into(),
                exhaustive_path.display().to_string(),
                rust_exhaustive.display().to_string(),
            ],
            &[],
        )?;
        run_command(
            &[
                bun_s.clone(),
                ts_s.clone(),
                "dump".into(),
                exhaustive_path.display().to_string(),
                bun_exhaustive.display().to_string(),
            ],
            &[("LAYOUT_SOURCE", source_s.clone())],
        )?;
        let (ex_rust_sha, ex_bun_sha, ex_count) =
            compare_dumps("exhaustive", &exhaustive, &rust_exhaustive, &bun_exhaustive)?;

        // Representative benchmark workload parity.
        let bench = bench_cases();
        let bench_path = tmp.join("bench.wl");
        write_workload(&bench_path, &bench, BENCH_REPEAT)
            .map_err(|error| format!("write bench workload: {error}"))?;
        let bench_wl_sha = sha256_file(&bench_path)?;
        let rust_bench_out = tmp.join("rust-bench.out");
        let bun_bench_out = tmp.join("bun-bench.out");
        run_command(
            &[
                exe.display().to_string(),
                "dump".into(),
                bench_path.display().to_string(),
                rust_bench_out.display().to_string(),
            ],
            &[],
        )?;
        run_command(
            &[
                bun_s.clone(),
                ts_s.clone(),
                "dump".into(),
                bench_path.display().to_string(),
                bun_bench_out.display().to_string(),
            ],
            &[("LAYOUT_SOURCE", source_s.clone())],
        )?;
        let (bench_rust_sha, bench_bun_sha, bench_count) =
            compare_dumps("bench", &bench, &rust_bench_out, &bun_bench_out)?;

        // Timing: both runners consume the identical benchmark workload.
        let (rust_bench_text, rust_bench_wall) = run_command(
            &[
                exe.display().to_string(),
                "bench".into(),
                bench_path.display().to_string(),
                passes.to_string(),
            ],
            &[],
        )?;
        let (bun_bench_text, bun_bench_wall) = run_command(
            &[
                bun_s.clone(),
                ts_s.clone(),
                "bench".into(),
                bench_path.display().to_string(),
                passes.to_string(),
            ],
            &[("LAYOUT_SOURCE", source_s.clone())],
        )?;
        let rust_bench = parse_last_json(&rust_bench_text, "rust bench")?;
        let bun_bench = parse_last_json(&bun_bench_text, "bun bench")?;
        let ops = rust_bench["ops"]
            .as_u64()
            .ok_or_else(|| "missing rust ops".to_string())?;
        if bun_bench["ops"].as_u64() != Some(ops) {
            return Err("operation count mismatch between Rust and Bun".into());
        }
        let rust_pass_ns: Vec<f64> = rust_bench["pass_ns"]
            .as_array()
            .ok_or_else(|| "missing rust pass_ns".to_string())?
            .iter()
            .filter_map(|value| value.as_f64())
            .collect();
        let bun_pass_ns: Vec<f64> = bun_bench["pass_ns"]
            .as_array()
            .ok_or_else(|| "missing bun pass_ns".to_string())?
            .iter()
            .filter_map(|value| value.as_f64())
            .collect();
        let rust_median_ns = median(&rust_pass_ns);
        let bun_median_ns = median(&bun_pass_ns);
        let rust_alloc_count = rust_bench["alloc_count"].as_u64().unwrap_or(0);
        let rust_alloc_bytes = rust_bench["alloc_bytes"].as_u64().unwrap_or(0);
        let bun_malloc_count = bun_bench["malloc_count"].as_u64().unwrap_or(0);
        let bun_malloc_bytes = bun_bench["malloc_requested_bytes"].as_u64().unwrap_or(0);

        // Candidate acquisition: regenerate from reviewed TS and cold-build.
        let gen_out = tmp.join("acquired-generated.rs");
        let gen_graph = tmp.join("acquired-graph.json");
        let (gen_text, gen_wall) = run_command(
            &[
                generator.display().to_string(),
                "--source".into(),
                source_s.clone(),
                "--out".into(),
                gen_out.display().to_string(),
                "--graph-out".into(),
                gen_graph.display().to_string(),
            ],
            &[],
        )?;
        let gen_json = parse_last_json(&gen_text, "layout-generate")?;
        let actual_generated = fs::read(manifest.join("src/generated.rs"))
            .map_err(|error| format!("read generated.rs: {error}"))?;
        let actual_graph = fs::read(layout_dir.join("results/graph.json"))
            .map_err(|error| format!("read results/graph.json: {error}"))?;
        let acquired_generated =
            fs::read(&gen_out).map_err(|error| format!("read regenerated candidate: {error}"))?;
        let acquired_graph =
            fs::read(&gen_graph).map_err(|error| format!("read regenerated graph: {error}"))?;
        let regeneration_matches =
            actual_generated == acquired_generated && actual_graph == acquired_graph;

        let cold_target = tmp.join("cold-target");
        let cold_start = Instant::now();
        let manifest_path = manifest.join("Cargo.toml");
        let cargo_output = Command::new("cargo")
            .args([
                "build",
                "--release",
                "--offline",
                "--locked",
                "--manifest-path",
                &manifest_path.display().to_string(),
            ])
            .env("CARGO_TARGET_DIR", &cold_target)
            .output()
            .map_err(|error| format!("spawn cold cargo build: {error}"))?;
        let cold_build_s = cold_start.elapsed().as_secs_f64();
        if !cargo_output.status.success() {
            return Err(format!(
                "cold release build failed:\n{}\n{}",
                String::from_utf8_lossy(&cargo_output.stdout),
                String::from_utf8_lossy(&cargo_output.stderr)
            ));
        }
        let artifact = cold_target.join("release/layout-bench");
        let artifact_bytes = fs::metadata(&artifact).map(|meta| meta.len()).unwrap_or(0);
        let bun_bytes = fs::metadata(bun).map(|meta| meta.len()).unwrap_or(0);

        let rust_ns_per_op = rust_median_ns / ops as f64;
        let bun_ns_per_op = bun_median_ns / ops as f64;
        let per_op_saving_ns = bun_ns_per_op - rust_ns_per_op;
        let acquisition_ns = (gen_wall + cold_build_s) * 1e9;
        let break_even_ops = if per_op_saving_ns > 0.0 {
            Some((acquisition_ns / per_op_saving_ns).round() as u64)
        } else {
            None
        };
        let rust_workload_load_ms =
            rust_bench["workload_load_ns"].as_u64().unwrap_or(0) as f64 / 1e6;
        let bun_workload_load_ms = bun_bench["workload_load_ms"].as_f64().unwrap_or(0.0);
        let bun_module_import_ms = bun_bench["module_import_ms"].as_f64().unwrap_or(0.0);

        let report = json!({
            "schema": "claude-bench-layout.benchmark.v1",
            "timestamp_unix": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            "host": {
                "os": env::consts::OS,
                "arch": env::consts::ARCH,
                "rustc": tool_version(&["rustc", "--version"]),
                "cargo": tool_version(&["cargo", "--version"]),
                "bun": tool_version(&[&bun_s, "--version"]),
            },
            "source": {
                "upstream_revision": head,
                "layout_dir": source_s,
                "generated_sha256": sha256_bytes(&actual_generated),
                "graph_sha256": sha256_bytes(&actual_graph),
                "graph_digest_sha256": gen_json["graph_digest_sha256"],
            },
            "api": {
                "input": "borrowed &[u16] UTF-16 code units",
                "outputs": ["cell_width: usize", "charged_width: usize"],
                "lone_surrogates": "processed as individual code points when not part of a high+low surrogate pair",
                "allocation_per_call": 0,
            },
            "correctness": {
                "oracle": "unmodified pinned TypeScript via Bun",
                "candidate": "generated native Rust",
                "exact_match": true,
                "exhaustive": {
                    "cases": ex_count,
                    "description": "all 0x110000 code points (surrogates as lone units) plus fixed mixed strings",
                    "workload_sha256": exhaustive_wl_sha,
                    "rust_dump_sha256": ex_rust_sha,
                    "bun_dump_sha256": ex_bun_sha,
                },
                "benchmark_workload": {
                    "cases": bench_count,
                    "repeat": BENCH_REPEAT,
                    "workload_sha256": bench_wl_sha,
                    "rust_dump_sha256": bench_rust_sha,
                    "bun_dump_sha256": bench_bun_sha,
                },
                "fixed_cases": fixed_cases().len(),
            },
            "workload": {
                "seed": format!("{:#x}", claude_bench_layout::workload::SEED),
                "cases": bench_count,
                "repeat": BENCH_REPEAT,
                "ops_per_pass": ops,
                "passes": passes,
            },
            "timing": {
                "bun": {
                    "pass_ms": bun_pass_ns.iter().map(|ns| (ns / 1e6 * 10000.0).round() / 10000.0).collect::<Vec<_>>(),
                    "median_ns_per_op": (bun_ns_per_op * 100.0).round() / 100.0,
                    "median_ops_per_sec": (ops as f64 / (bun_median_ns / 1e9)).round(),
                    "process_wall_s": (bun_bench_wall * 10000.0).round() / 10000.0,
                    "module_import_ms": (bun_module_import_ms * 1000.0).round() / 1000.0,
                    "workload_load_ms": (bun_workload_load_ms * 1000.0).round() / 1000.0,
                },
                "rust": {
                    "pass_ms": rust_pass_ns.iter().map(|ns| (ns / 1e6 * 10000.0).round() / 10000.0).collect::<Vec<_>>(),
                    "median_ns_per_op": (rust_ns_per_op * 100.0).round() / 100.0,
                    "median_ops_per_sec": (ops as f64 / (rust_median_ns / 1e9)).round(),
                    "process_wall_s": (rust_bench_wall * 10000.0).round() / 10000.0,
                    "workload_load_ms": (rust_workload_load_ms * 1000.0).round() / 1000.0,
                },
                "median_speedup": (bun_median_ns / rust_median_ns * 100.0).round() / 100.0,
                "scope": "in-process compute passes calling both helpers on every case; process wall includes startup, module import/load and allocation pass",
            },
            "allocations": {
                "rust": {
                    "measurement": "exact global allocator wrapper, single full pass",
                    "alloc_count_total": rust_alloc_count,
                    "alloc_bytes_total": rust_alloc_bytes,
                    "allocs_per_op": rust_alloc_count as f64 / ops as f64,
                    "allocated_bytes_per_op": rust_alloc_bytes as f64 / ops as f64,
                },
                "bun": {
                    "measurement": "bun:jsc heapStats mimalloc counters, single full pass; process-level proxy including JSC internals",
                    "malloc_count_total": bun_malloc_count,
                    "malloc_requested_bytes_total": bun_malloc_bytes,
                    "malloc_count_per_op": bun_malloc_count as f64 / ops as f64,
                    "malloc_requested_bytes_per_op": bun_malloc_bytes as f64 / ops as f64,
                    "jsc_heap_growth_bytes": bun_bench["jsc_heap_growth_bytes"],
                    "object_count_growth": bun_bench["object_count_growth"],
                },
                "note": "Rust helpers borrow &[u16] and allocate no memory per call; Bun counters are process-level proxies.",
            },
            "acquisition": {
                "definition": "one-time cost to acquire the native candidate: regenerate Rust from reviewed pinned TS and cold-build release binaries; break-even compares that cost with measured per-op savings under resident reuse",
                "generation_ms": (gen_wall * 1000.0 * 100.0).round() / 100.0,
                "cold_build_s": (cold_build_s * 1000.0).round() / 1000.0,
                "total_acquisition_ms": (acquisition_ns / 1e6 * 100.0).round() / 100.0,
                "regeneration_matches_saved_files": regeneration_matches,
                "generated_bytes": actual_generated.len(),
                "generated_sha256": sha256_bytes(&actual_generated),
                "rust_release_binary_bytes": artifact_bytes,
                "bun_binary_bytes": bun_bytes,
                "break_even_ops_after_acquisition": break_even_ops,
                "per_op_saving_ns": (per_op_saving_ns * 100.0).round() / 100.0,
                "runtime_input": {
                    "rust_function_boundary": "borrowed &[u16], no conversion or copy",
                    "rust_workload_load_ms": (rust_workload_load_ms * 1000.0).round() / 1000.0,
                    "bun_module_import_ms": (bun_module_import_ms * 1000.0).round() / 1000.0,
                    "bun_workload_load_ms": (bun_workload_load_ms * 1000.0).round() / 1000.0,
                },
            },
        });
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
        fs::write(
            output,
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())? + "\n",
        )
        .map_err(|error| format!("write {}: {error}", output.display()))?;
        println!(
            "{}",
            json!({
                "exact_match": true,
                "exhaustive_cases": ex_count,
                "bench_cases": bench_count,
                "bun_median_ns_per_op": report["timing"]["bun"]["median_ns_per_op"],
                "rust_median_ns_per_op": report["timing"]["rust"]["median_ns_per_op"],
                "median_speedup": report["timing"]["median_speedup"],
                "rust_alloc_count": rust_alloc_count,
                "acquisition_ms": report["acquisition"]["total_acquisition_ms"],
                "break_even_ops": break_even_ops,
                "output": output.display().to_string(),
            })
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        return Err("usage: layout-bench dump <workload> <out> | bench <workload> [passes] | qualify [--bun PATH] [--source PATH] [--passes N] [--output PATH]".into());
    }
    match args[0].as_str() {
        "dump" => {
            if args.len() != 3 {
                return Err("usage: layout-bench dump <workload> <out>".into());
            }
            let workload = load_workload(Path::new(&args[1]))?;
            dump_output(&workload, Path::new(&args[2]))?;
            Ok(())
        }
        "bench" => {
            if args.len() < 2 || args.len() > 3 {
                return Err("usage: layout-bench bench <workload> [passes]".into());
            }
            let passes = if args.len() == 3 {
                args[2]
                    .parse::<usize>()
                    .map_err(|_| "passes must be an integer".to_string())?
            } else {
                5
            };
            if passes == 0 {
                return Err("passes must be positive".into());
            }
            bench_native(Path::new(&args[1]), passes)
        }
        "qualify" => {
            let mut bun = PathBuf::from(DEFAULT_BUN);
            let mut source = PathBuf::from(DEFAULT_SOURCE);
            let mut passes = 5usize;
            let mut output =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../results/benchmark.json");
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--bun" => {
                        index += 1;
                        bun = PathBuf::from(
                            args.get(index)
                                .ok_or_else(|| "missing --bun value".to_string())?,
                        );
                    }
                    "--source" => {
                        index += 1;
                        source = PathBuf::from(
                            args.get(index)
                                .ok_or_else(|| "missing --source value".to_string())?,
                        );
                    }
                    "--passes" => {
                        index += 1;
                        passes = args
                            .get(index)
                            .ok_or_else(|| "missing --passes value".to_string())?
                            .parse()
                            .map_err(|_| "passes must be an integer".to_string())?;
                    }
                    "--output" => {
                        index += 1;
                        output = PathBuf::from(
                            args.get(index)
                                .ok_or_else(|| "missing --output value".to_string())?,
                        );
                    }
                    other => return Err(format!("unknown argument {other:?}")),
                }
                index += 1;
            }
            if passes == 0 {
                return Err("passes must be positive".into());
            }
            qualify(&bun, &source, passes, &output)
        }
        other => Err(format!("unknown mode {other:?}")),
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("layout-bench: {error}");
        process::exit(2);
    }
}
