//! Measured benchmark (optimized/eager), cold-open child mode and expected-case checks.
use crate::controls::{run_controls, ControlsHost};
use crate::host::{load_meta_from_corpus, Host, Mode};
use crate::mem::{delta_mem, round3, sample_memory};
use crate::rng::Rng;
use ozchat_core::engine_eager::EagerEngine;
use ozchat_core::engine_lazy::{SwitchResult, ViewportResult};
use ozchat_core::error::*;
use ozchat_core::hash::{sha256_hex, Sha256Acc};
use ozchat_core::lru::CacheCaps;
use ozchat_core::render::Counts;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn counts_json(c: &Counts) -> Value {
    json!({
        "codeLines": c.code_lines,
        "tokens": c.tokens,
        "embeds": c.embeds,
        "attachments": c.attachments,
        "reactionTypes": c.reaction_types,
        "reactionTotal": c.reaction_total,
        "replies": c.replies,
        "mentions": c.mentions,
    })
}

pub trait BenchHost {
    fn bh_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult>;
    fn bh_switch(&mut self, channel: &str) -> CoreResult<SwitchResult>;
    fn bh_stats(&self) -> Value;
    fn bh_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult>;
    fn bh_close(&mut self);
}

#[allow(clippy::large_enum_variant)]
pub enum BenchHostKind {
    Opt(Host),
    Eager(EagerEngine),
}

impl BenchHostKind {
    fn render(&mut self, ch: &str, s: i64, r: i64, c: i64) -> CoreResult<ViewportResult> {
        match self {
            BenchHostKind::Opt(h) => h.render_viewport(ch, s, r, c),
            BenchHostKind::Eager(h) => h.render_viewport(ch, s, r, c),
        }
    }
    fn switch(&mut self, ch: &str) -> CoreResult<SwitchResult> {
        match self {
            BenchHostKind::Opt(h) => h.switch_channel(ch),
            BenchHostKind::Eager(h) => h.switch_channel(ch),
        }
    }
    fn stats(&self) -> Value {
        match self {
            BenchHostKind::Opt(h) => h.get_stats(),
            BenchHostKind::Eager(h) => h.stats_json(),
        }
    }
    fn render_values(
        &mut self,
        ch: Option<&Value>,
        s: Option<&Value>,
        r: Option<&Value>,
        c: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        match self {
            BenchHostKind::Opt(h) => h.render_viewport_values(ch, s, r, c),
            BenchHostKind::Eager(h) => h.render_viewport_values(ch, s, r, c),
        }
    }
    fn close(&mut self) {
        match self {
            BenchHostKind::Opt(h) => h.close(),
            BenchHostKind::Eager(h) => h.close(),
        }
    }
}

impl ControlsHost for BenchHostKind {
    fn c_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render(channel, scroll_line, rows, cols)
    }
    fn c_render_values(
        &mut self,
        ch: Option<&Value>,
        s: Option<&Value>,
        r: Option<&Value>,
        c: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_values(ch, s, r, c)
    }
    fn c_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch(channel)
    }
    fn c_stats(&self) -> Value {
        self.stats()
    }
}

impl BenchHost for Host {
    fn bh_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport(channel, scroll_line, rows, cols)
    }
    fn bh_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch_channel(channel)
    }
    fn bh_stats(&self) -> Value {
        self.get_stats()
    }
    fn bh_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport_values(channel_v, scroll_v, rows_v, cols_v)
    }
    fn bh_close(&mut self) {
        self.close()
    }
}

impl BenchHost for EagerEngine {
    fn bh_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport(channel, scroll_line, rows, cols)
    }
    fn bh_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch_channel(channel)
    }
    fn bh_stats(&self) -> Value {
        self.stats_json()
    }
    fn bh_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport_values(channel_v, scroll_v, rows_v, cols_v)
    }
    fn bh_close(&mut self) {
        self.close()
    }
}

impl BenchHost for BenchHostKind {
    fn bh_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render(channel, scroll_line, rows, cols)
    }
    fn bh_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch(channel)
    }
    fn bh_stats(&self) -> Value {
        self.stats()
    }
    fn bh_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_values(channel_v, scroll_v, rows_v, cols_v)
    }
    fn bh_close(&mut self) {
        self.close()
    }
}

pub fn check_expected<H: BenchHost>(host: &mut H, expected_path: &Path) -> Value {
    let raw = match fs::read_to_string(expected_path) {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "cases": 0, "expectedCases": 0, "matched": 0, "failed": 0,
                "allMatched": false, "elapsedMs": 0.0,
                "error": format!("cannot read expected.json: {e}"), "samples": []
            })
        }
    };
    let v: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({"cases": []}));
    let cases = v["cases"].as_array().cloned().unwrap_or_default();
    let start = Instant::now();
    let mut matched = 0u64;
    let mut failed = 0u64;
    let mut samples: Vec<Value> = Vec::new();
    for (k, c) in cases.iter().enumerate() {
        let channel = c["channel"].as_str().unwrap_or("");
        let scroll = c["scrollLine"].as_i64().unwrap_or(0);
        let rows = c["rows"].as_i64().unwrap_or(0);
        let cols = c["cols"].as_i64().unwrap_or(0);
        let exp_text = c["textSha256"].as_str().unwrap_or("");
        let exp_metrics = c["metricsSha256"].as_str().unwrap_or("");
        let r = host.bh_render(channel, scroll, rows, cols);
        match r {
            Ok(r) => {
                let got_text = sha256_hex(r.text.as_bytes());
                let got_metrics = sha256_hex(r.metrics_json.as_bytes());
                let ok = got_text == exp_text && got_metrics == exp_metrics;
                if ok {
                    matched += 1;
                } else {
                    failed += 1;
                }
                let interesting = samples.len() < 10
                    && (k < 4 || channel == "unicode-zoo" || (channel == "dev" && cols == 40));
                if interesting {
                    let preview: Vec<String> =
                        r.text.split('\n').take(3).map(|s| s.to_string()).collect();
                    samples.push(json!({
                        "channel": channel, "scrollLine": scroll, "rows": rows, "cols": cols,
                        "textSha256": got_text, "metricsSha256": got_metrics,
                        "matched": ok, "clippedRows": r.clipped_rows, "maxRowCells": r.max_row_cells,
                        "counts": counts_json(&r.counts), "previewLines": preview,
                    }));
                }
            }
            Err(e) => {
                failed += 1;
                if samples.len() < 10 {
                    samples.push(json!({
                        "channel": channel, "scrollLine": scroll, "rows": rows, "cols": cols,
                        "matched": false, "error": {"code": e.code, "message": e.message}
                    }));
                }
            }
        }
    }
    let elapsed = round3(start.elapsed().as_secs_f64() * 1000.0);
    json!({
        "cases": cases.len(),
        "expectedCases": cases.len(),
        "matched": matched,
        "failed": failed,
        "allMatched": failed == 0,
        "elapsedMs": elapsed,
        "samples": samples,
    })
}

#[derive(Clone, Debug)]
pub struct ChannelRow {
    pub id: String,
    pub messages: u64,
    pub rows: u64,
}

pub fn channels_from_finalize(fin: &Value) -> Vec<ChannelRow> {
    fin["perChannel"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| ChannelRow {
                    id: c["id"].as_str().unwrap_or("").to_string(),
                    messages: c["messages"].as_u64().unwrap_or(0),
                    rows: c["rows"].as_u64().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn channel_info_json(channels: &[ChannelRow]) -> Vec<Value> {
    channels
        .iter()
        .map(|c| json!({"id": c.id, "messages": c.messages, "rows": c.rows}))
        .collect()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((p / 100.0) * sorted.len() as f64).ceil() as isize - 1)
        .clamp(0, sorted.len() as isize - 1) as usize;
    sorted[idx]
}

pub fn summarize(samples_ms: &[f64]) -> Value {
    if samples_ms.is_empty() {
        return json!({"count": 0, "minMs": 0.0, "p50Ms": 0.0, "p95Ms": 0.0, "p99Ms": 0.0, "maxMs": 0.0, "meanMs": 0.0, "totalMs": 0.0});
    }
    let mut s = samples_ms.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let sum: f64 = s.iter().sum();
    json!({
        "count": s.len(),
        "minMs": round3(s[0]),
        "p50Ms": round3(percentile(&s, 50.0)),
        "p95Ms": round3(percentile(&s, 95.0)),
        "p99Ms": round3(percentile(&s, 99.0)),
        "maxMs": round3(*s.last().unwrap()),
        "meanMs": round3(sum / s.len() as f64),
        "totalMs": round3(sum),
    })
}

struct Phase {
    timings: Vec<f64>,
    samples: Vec<Value>,
}

impl Phase {
    fn new() -> Self {
        Self {
            timings: Vec::new(),
            samples: Vec::new(),
        }
    }
    fn to_json(&self) -> Value {
        json!({"summary": summarize(&self.timings), "samples": self.samples})
    }
}

pub fn scroll_bench<H: BenchHost>(host: &mut H, channels: &[ChannelRow]) -> Value {
    let mut rng = Rng::new(0x5c2011);
    let rows_choices = [30i64, 36, 40];
    let cols_choices = [36i64, 40, 64, 72, 80, 120];
    for k in 0..48usize {
        let ci = &channels[k % channels.len()];
        let scroll = rng.int(ci.rows as usize) as i64;
        host.bh_render(
            &ci.id,
            scroll,
            rows_choices[k % 3],
            cols_choices[k % cols_choices.len()],
        )
        .expect("warmup viewport");
    }
    let mut random = Phase::new();
    let mut sequential = Phase::new();
    let mut narrow = Phase::new();
    let mut digest_acc = Sha256Acc::new();
    for k in 0..480usize {
        let ci = &channels[rng.int(channels.len())];
        let rows = rows_choices[rng.int(3)];
        let cols = cols_choices[rng.int(cols_choices.len())];
        let scroll = rng.int(ci.rows as usize) as i64;
        let t0 = Instant::now();
        let r = host
            .bh_render(&ci.id, scroll, rows, cols)
            .expect("random viewport");
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        random.timings.push(dt);
        digest_acc.update(r.digest.as_bytes());
        if k % 24 == 0 {
            random.samples.push(json!({
                "k": k, "channel": ci.id, "scrollLine": scroll, "rows": rows, "cols": cols,
                "ms": round3(dt), "digest": &r.digest[..16], "totalRows": r.total_rows,
            }));
        }
    }
    let mut seq_n = 0usize;
    for (c, ci) in channels.iter().enumerate() {
        let cols = if c % 2 == 0 { 80i64 } else { 40i64 };
        let mut s = 0u64;
        while s < ci.rows {
            let t0 = Instant::now();
            let r = host
                .bh_render(&ci.id, s as i64, 36, cols)
                .expect("sequential viewport");
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            sequential.timings.push(dt);
            digest_acc.update(r.digest.as_bytes());
            if seq_n.is_multiple_of(61) {
                sequential.samples.push(json!({
                    "channel": ci.id, "scrollLine": s, "rows": 36, "cols": cols,
                    "ms": round3(dt), "digest": &r.digest[..16], "lastLine": s + r.visible_rows as u64 - 1,
                }));
            }
            seq_n += 1;
            s += 36;
        }
    }
    for k in 0..120usize {
        let ci = &channels[rng.int(channels.len())];
        let cols = [24i64, 28, 32][rng.int(3)];
        let rows = rows_choices[rng.int(3)];
        let scroll = rng.int(ci.rows as usize) as i64;
        let t0 = Instant::now();
        let r = host
            .bh_render(&ci.id, scroll, rows, cols)
            .expect("narrow viewport");
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        narrow.timings.push(dt);
        digest_acc.update(r.digest.as_bytes());
        if k % 15 == 0 {
            narrow.samples.push(json!({
                "k": k, "channel": ci.id, "scrollLine": scroll, "rows": rows, "cols": cols,
                "ms": round3(dt), "clippedRows": r.clipped_rows, "maxRowCells": r.max_row_cells,
                "digest": &r.digest[..16],
            }));
        }
    }
    let mut all: Vec<f64> = Vec::with_capacity(1695);
    all.extend_from_slice(&random.timings);
    all.extend_from_slice(&sequential.timings);
    all.extend_from_slice(&narrow.timings);
    json!({
        "warmupCalls": 48,
        "timedCalls": all.len(),
        "summary": summarize(&all),
        "byPhase": {
            "random": random.to_json(),
            "sequential": sequential.to_json(),
            "narrow": narrow.to_json(),
        },
        "timingsMs": all.iter().map(|x| round3(*x)).collect::<Vec<_>>(),
        "digestOfViewportDigests": digest_acc.finish_hex(),
    })
}

pub fn switch_bench<H: BenchHost>(host: &mut H, channels: &[ChannelRow]) -> Value {
    let mut rng = Rng::new(0x5a17c4);
    let mut timings: Vec<f64> = Vec::new();
    let mut samples: Vec<Value> = Vec::new();
    let mut rows_ok = true;
    let mut cold = 0u64;
    let mut warm = 0u64;
    for k in 0..240usize {
        let ci = &channels[rng.int(channels.len())];
        let t0 = Instant::now();
        let sw = host.bh_switch(&ci.id).expect("switch");
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        timings.push(dt);
        if sw.cold {
            cold += 1;
        } else {
            warm += 1;
        }
        let r = host
            .bh_render(&ci.id, rng.int(ci.rows as usize) as i64, 36, 80)
            .expect("viewport after switch");
        if r.total_rows as u64 != ci.rows
            || sw.total_rows as u64 != ci.rows
            || sw.message_count as u64 != ci.messages
        {
            rows_ok = false;
        }
        if k % 24 == 0 {
            samples.push(json!({
                "k": k, "channel": ci.id, "switchMs": round3(dt), "cold": sw.cold,
                "indexBytes": sw.index_bytes, "digest": &r.digest[..16],
            }));
        }
    }
    json!({
        "calls": 240,
        "coldSwitches": cold,
        "warmSwitches": warm,
        "allRowsMatch": rows_ok,
        "summary": summarize(&timings),
        "timingsMs": timings.iter().map(|x| round3(*x)).collect::<Vec<_>>(),
        "samples": samples,
    })
}

fn runtime_info() -> Value {
    let pid = std::process::id();
    let now_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    json!({
        "runtime": "rust-native",
        "binary": "ozchat",
        "packageVersion": env!("CARGO_PKG_VERSION"),
        "rustc": env!("OZCHAT_RUSTC_VERSION"),
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "pid": pid,
        "nowUnixMs": now_unix_ms,
        "measuredProcessHasJsRuntime": false,
        "jsRuntimeInProcess": false,
        "allocator": "counting global allocator (heap bytes) + glibc; memory from /proc/self/smaps_rollup",
        "coreWasmCompatible": true,
    })
}

pub fn run_cold_open(variant: &str, corpus: &Path, data: &Path, expected: &Path) -> Value {
    let start = sample_memory();
    let mut out = json!({});
    if variant == "optimized" {
        let t0 = Instant::now();
        let mut host = match Host::create(corpus, data, Mode::Open, CacheCaps::default()) {
            Ok(h) => h,
            Err(e) => {
                return json!({"error": true, "code": e.code, "message": e.message});
            }
        };
        let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let sw = host.switch_channel("general");
        let switch_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let t2 = Instant::now();
        let first = host.render_viewport("general", 100, 36, 80);
        let first_vp_ms = t2.elapsed().as_secs_f64() * 1000.0;
        let after_open = sample_memory();
        let correctness = check_expected(&mut host, expected);
        let steady = sample_memory();
        let stats = host.get_stats();
        host.close();
        out = json!({
            "runtime": runtime_info(),
            "host": "optimized",
            "variant": "native-optimized",
            "mode": "open",
            "expectedCases": correctness["cases"],
            "expectedMatched": correctness["matched"],
            "expectedMismatched": correctness["failed"],
            "firstSwitch": sw.map(|s| json!({"channel": s.channel, "messageCount": s.message_count, "totalRows": s.total_rows, "cold": s.cold})).unwrap_or(json!(null)),
            "firstViewportOk": first.is_ok(),
            "memory": {
                "start": start,
                "afterOpen": after_open,
                "steadyState": steady,
                "deltaAfterOpenPssMiB": round3(after_open["pssMiB"].as_f64().unwrap_or(0.0) - start["pssMiB"].as_f64().unwrap_or(0.0)),
                "deltaAfterOpenRssMiB": round3(after_open["rssMiB"].as_f64().unwrap_or(0.0) - start["rssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyPssMiB": round3(steady["pssMiB"].as_f64().unwrap_or(0.0) - start["pssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyRssMiB": round3(steady["rssMiB"].as_f64().unwrap_or(0.0) - start["rssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyHeapAllocatedMiB": round3(steady["heapAllocatedMiB"].as_f64().unwrap_or(0.0) - start["heapAllocatedMiB"].as_f64().unwrap_or(0.0)),
            },
            "timing": {
                "openMs": round3(open_ms),
                "firstSwitchMs": round3(switch_ms),
                "firstViewportMs": round3(first_vp_ms),
                "renderAllCasesMs": correctness["elapsedMs"],
            },
            "stats": stats,
        });
    } else {
        let t0 = Instant::now();
        let meta = load_meta_from_corpus(corpus).expect("meta");
        let mut host = EagerEngine::new(meta);
        let raw = fs::read(corpus.join("messages.jsonl")).expect("corpus");
        let mut pos = 0usize;
        while pos < raw.len() {
            let nl = raw[pos..].iter().position(|&b| b == b'\n').map(|p| p + pos);
            let end = nl.unwrap_or(raw.len());
            if end > pos {
                let s = std::str::from_utf8(&raw[pos..end]).expect("utf8");
                host.append_json_line(s).expect("append");
            }
            if nl.is_none() {
                break;
            }
            pos = end + 1;
        }
        let _ = host.finalize().expect("finalize");
        let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let after_open = sample_memory();
        let correctness = check_expected(&mut host, expected);
        let steady = sample_memory();
        let stats = host.stats_json();
        host.close();
        out = json!({
            "runtime": runtime_info(),
            "host": "eager",
            "variant": "native-eager",
            "mode": "reingest",
            "expectedCases": correctness["cases"],
            "expectedMatched": correctness["matched"],
            "expectedMismatched": correctness["failed"],
            "memory": {
                "start": start,
                "afterOpen": after_open,
                "steadyState": steady,
                "deltaAfterOpenPssMiB": round3(after_open["pssMiB"].as_f64().unwrap_or(0.0) - start["pssMiB"].as_f64().unwrap_or(0.0)),
                "deltaAfterOpenRssMiB": round3(after_open["rssMiB"].as_f64().unwrap_or(0.0) - start["rssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyPssMiB": round3(steady["pssMiB"].as_f64().unwrap_or(0.0) - start["pssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyRssMiB": round3(steady["rssMiB"].as_f64().unwrap_or(0.0) - start["rssMiB"].as_f64().unwrap_or(0.0)),
                "deltaSteadyHeapAllocatedMiB": round3(steady["heapAllocatedMiB"].as_f64().unwrap_or(0.0) - start["heapAllocatedMiB"].as_f64().unwrap_or(0.0)),
            },
            "timing": {
                "openMs": round3(open_ms),
                "firstSwitchMs": null,
                "firstViewportMs": null,
                "renderAllCasesMs": correctness["elapsedMs"],
            },
            "stats": stats,
        });
    }
    out
}

pub fn cmd_cold_open(args: &[String]) -> i32 {
    let variant = arg(args, "--variant").unwrap_or_else(|| "optimized".to_string());
    let corpus = PathBuf::from(arg(args, "--corpus").unwrap_or_default());
    let data = PathBuf::from(arg(args, "--data").unwrap_or_default());
    let expected = PathBuf::from(arg(args, "--expected").unwrap_or_default());
    let out = run_cold_open(&variant, &corpus, &data, &expected);
    println!("{}", serde_json::to_string(&out).unwrap());
    0
}

fn arg(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name && i + 1 < args.len() {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

fn req_arg(args: &[String], name: &str) -> String {
    match arg(args, name) {
        Some(v) => v,
        None => {
            eprintln!("missing required argument {name}");
            std::process::exit(2);
        }
    }
}

fn write_json(path: &Path, v: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string());
    s.push('\n');
    fs::write(path, s).expect("write json");
}

pub fn cmd_bench(args: &[String]) -> i32 {
    let variant = arg(args, "--variant").unwrap_or_else(|| "optimized".to_string());
    if variant != "optimized" && variant != "eager" {
        eprintln!("bad --variant {variant}");
        return 2;
    }
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(
        arg(args, "--data").unwrap_or_else(|| "/tmp/opencode/ozma-discord-native/data".to_string()),
    );
    let expected = PathBuf::from(
        arg(args, "--expected").unwrap_or_else(|| "../channel/results/expected.json".to_string()),
    );
    let out_path = PathBuf::from(req_arg(args, "--out"));
    let work_root = PathBuf::from(
        arg(args, "--work")
            .unwrap_or_else(|| format!("/tmp/opencode/ozma-discord-native/bench-{variant}")),
    );
    let _ = fs::create_dir_all(&work_root);
    if let Some(p) = out_path.parent() {
        let _ = fs::create_dir_all(p);
    }

    let corpus_manifest: Value = fs::read_to_string(corpus.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    let total_expected = corpus_manifest["messages"].as_u64().unwrap_or(6000) as usize;
    let raw = fs::read(corpus.join("messages.jsonl")).expect("read corpus");
    let corpus_sha = sha256_hex(&raw);

    let start_mem = sample_memory();
    let create_t0 = Instant::now();
    let mut host_kind = match variant.as_str() {
        "optimized" => match Host::create(&corpus, &data, Mode::Fresh, CacheCaps::default()) {
            Ok(h) => BenchHostKind::Opt(h),
            Err(e) => {
                eprintln!("create failed: {e}");
                return 1;
            }
        },
        _ => match load_meta_from_corpus(&corpus) {
            Ok(meta) => BenchHostKind::Eager(EagerEngine::new(meta)),
            Err(e) => {
                eprintln!("create failed: {e}");
                return 1;
            }
        },
    };
    let create_ms = create_t0.elapsed().as_secs_f64() * 1000.0;
    let after_create_mem = sample_memory();

    let checkpoints_set = [100usize, 500, 1000, 2000, 5000];
    let mut checkpoints: Vec<Value> = Vec::new();
    let ingest_t0 = Instant::now();
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos < raw.len() {
        let nl = raw[pos..].iter().position(|&b| b == b'\n').map(|p| p + pos);
        let end = nl.unwrap_or(raw.len());
        if end > pos {
            let res = match &mut host_kind {
                BenchHostKind::Opt(h) => h.append_raw_line(&raw[pos..end]),
                BenchHostKind::Eager(h) => match std::str::from_utf8(&raw[pos..end]) {
                    Ok(s) => h.append_json_line(s),
                    Err(e) => Err(CoreError::new(INVALID_MESSAGE, format!("utf8: {e}"))),
                },
            };
            if let Err(e) = res {
                eprintln!("ingest failed at line {}: {e}", count + 1);
                return 1;
            }
            count += 1;
            if checkpoints_set.contains(&count) || count == total_expected {
                let elapsed = ingest_t0.elapsed().as_secs_f64() * 1000.0;
                let mem = sample_memory();
                checkpoints.push(json!({
                    "messages": count,
                    "pctOfCorpus": round3(count as f64 / total_expected as f64 * 100.0),
                    "elapsedMs": round3(elapsed),
                    "final": count == total_expected,
                    "memory": mem,
                    "deltaFromStart": delta_mem(&mem, &start_mem),
                    "deltaFromCreate": delta_mem(&mem, &after_create_mem),
                }));
            }
        }
        if nl.is_none() {
            break;
        }
        pos = end + 1;
    }
    let ingest_ms = ingest_t0.elapsed().as_secs_f64() * 1000.0;
    let final_t0 = Instant::now();
    let fin = match &mut host_kind {
        BenchHostKind::Opt(h) => h.finalize(),
        BenchHostKind::Eager(h) => h.finalize(),
    };
    let fin = match fin {
        Ok(f) => f,
        Err(e) => {
            eprintln!("finalize failed: {e}");
            return 1;
        }
    };
    let finalize_ms = final_t0.elapsed().as_secs_f64() * 1000.0;
    drop(raw);
    let final_mem = sample_memory();
    let channels = channels_from_finalize(&fin);
    let channel_info = channel_info_json(&channels);
    let stats_after_load = host_kind.stats();

    // Cold-open child process (separate Rust process, no re-ingest in open mode).
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ozchat"));
    let child_out = Command::new(&exe)
        .arg("cold-open")
        .arg("--variant")
        .arg(&variant)
        .arg("--corpus")
        .arg(&corpus)
        .arg("--data")
        .arg(&data)
        .arg("--expected")
        .arg(&expected)
        .output();
    let cold_open: Value = match child_out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout);
            s.lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .and_then(|l| serde_json::from_str::<Value>(l).ok())
                .unwrap_or_else(|| json!({"error": true, "reason": "no child JSON"}))
        }
        Ok(o) => json!({
            "error": true,
            "status": o.status.code(),
            "stderrTail": String::from_utf8_lossy(&o.stderr).chars().rev().take(1500).collect::<String>().chars().rev().collect::<String>(),
        }),
        Err(e) => json!({"error": true, "spawnError": e.to_string()}),
    };

    let correctness = check_expected(&mut host_kind, &expected);
    let stats_after_correctness = host_kind.stats();
    let scroll = scroll_bench(&mut host_kind, &channels);
    let stats_after_scroll = host_kind.stats();
    let switches = switch_bench(&mut host_kind, &channels);
    let stats_after_switches = host_kind.stats();
    let controls = run_controls(
        &variant,
        &corpus,
        if variant == "optimized" {
            Some(&data)
        } else {
            None
        },
        &work_root.join("controls"),
        &channel_info,
        &mut host_kind,
    );
    let stats_final = host_kind.stats();
    host_kind.close();

    let caches = if variant == "optimized" {
        let mut budget_violations = 0u64;
        if let Some(obj) = stats_final["caches"].as_object() {
            for c in obj.values() {
                budget_violations += c["budgetViolations"].as_u64().unwrap_or(0);
            }
        }
        json!({
            "caps": stats_after_load["cacheCaps"],
            "snapshots": {
                "afterCorrectness": stats_after_correctness["caches"],
                "afterScroll": stats_after_scroll["caches"],
                "afterSwitches": stats_after_switches["caches"],
                "afterControls": stats_final["caches"],
            },
            "peaks": stats_final["cachePeaks"],
            "budgetInvariantViolations": budget_violations,
            "final": stats_final["caches"],
        })
    } else {
        Value::Null
    };

    let max_parsed_per_vp = stats_final
        .pointer("/counters/maxMessagesParsedPerViewport")
        .cloned()
        .unwrap_or(json!(0));
    let disk_reads = stats_final
        .pointer("/counters/diskReads")
        .cloned()
        .unwrap_or(json!(0));
    let disk_bytes_read = stats_final
        .pointer("/counters/diskBytesRead")
        .cloned()
        .unwrap_or(json!(0));
    let evictions_total: u64 = if variant == "optimized" {
        stats_final["caches"]
            .as_object()
            .map(|o| {
                o.values()
                    .map(|c| c["evictions"].as_u64().unwrap_or(0))
                    .sum()
            })
            .unwrap_or(0)
    } else {
        0
    };
    let host_label = if variant == "optimized" {
        "native-optimized"
    } else {
        "native-eager"
    };
    let result = json!({
        "schema": "ozma-discord-channel-bench/native/raw/1",
        "variant": host_label,
        "host": variant,
        "runtime": runtime_info(),
        "corpus": {
            "path": corpus.display().to_string(),
            "messages": count,
            "messagesBytes": corpus_manifest["messagesBytes"],
            "sha256": corpus_sha,
            "manifestSeed": corpus_manifest["seed"],
            "channelCount": channels.len(),
            "channels": corpus_manifest["channels"],
        },
        "finalize": fin,
        "memory": {
            "start": start_mem,
            "afterCreate": after_create_mem,
            "checkpoints": checkpoints,
            "final": final_mem,
            "deltas": {
                "afterCreateFromStart": delta_mem(&after_create_mem, &start_mem),
                "finalFromStart": delta_mem(&final_mem, &start_mem),
                "finalFromCreate": delta_mem(&final_mem, &after_create_mem),
            },
        },
        "timing": {
            "createMs": round3(create_ms),
            "ingestMs": round3(ingest_ms),
            "finalizeMs": round3(finalize_ms),
            "appendMeanMs": round3(ingest_ms / (count.max(1) as f64)),
            "totalLoadMs": round3(create_ms + ingest_ms + finalize_ms),
            "checkpointElapsedMs": checkpoints.iter().map(|c| json!({"messages": c["messages"], "elapsedMs": c["elapsedMs"]})).collect::<Vec<_>>(),
        },
        "correctness": correctness,
        "scrollBench": scroll,
        "channelSwitches": switches,
        "caches": caches,
        "summary": {
            "maxMessagesParsedPerViewport": max_parsed_per_vp,
            "diskReads": disk_reads,
            "diskBytesRead": disk_bytes_read,
            "cacheEvictionsTotal": evictions_total,
            "finalPssMiB": final_mem["pssMiB"],
            "finalRssMiB": final_mem["rssMiB"],
            "finalHeapAllocatedMiB": final_mem["heapAllocatedMiB"],
            "finalHeapPeakMiB": final_mem["heapPeakMiB"],
        },
        "stats": {
            "afterLoad": stats_after_load,
            "afterCorrectness": stats_after_correctness,
            "afterScroll": stats_after_scroll,
            "afterSwitches": stats_after_switches,
            "final": stats_final,
        },
        "coldOpen": cold_open,
        "controls": controls,
    });
    write_json(&out_path, &result);
    let scroll_p50 = result["scrollBench"]["summary"]["p50Ms"]
        .as_f64()
        .unwrap_or(0.0);
    let scroll_p95 = result["scrollBench"]["summary"]["p95Ms"]
        .as_f64()
        .unwrap_or(0.0);
    let scroll_p99 = result["scrollBench"]["summary"]["p99Ms"]
        .as_f64()
        .unwrap_or(0.0);
    let sw_p50 = result["channelSwitches"]["summary"]["p50Ms"]
        .as_f64()
        .unwrap_or(0.0);
    println!(
        "{host_label}: finalPss={}MiB finalRss={}MiB heapFinal={}MiB ingest={}ms finalize={}ms scrollP50={}ms P95={}ms P99={}ms switchP50={}ms correctness={}/{} controls={} maxParsed={} diskBytes={} evictions={}",
        result["memory"]["final"]["pssMiB"],
        result["memory"]["final"]["rssMiB"],
        result["memory"]["final"]["heapAllocatedMiB"],
        result["timing"]["ingestMs"],
        result["timing"]["finalizeMs"],
        scroll_p50, scroll_p95, scroll_p99, sw_p50,
        correctness["matched"], correctness["cases"], controls["pass"],
        result["summary"]["maxMessagesParsedPerViewport"],
        result["summary"]["diskBytesRead"],
        result["summary"]["cacheEvictionsTotal"],
    );
    0
}
