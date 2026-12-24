//! ozchat native host CLI. No JavaScript runtime is loaded or spawned in measured processes.
use ozchat_core::error::*;
use ozchat_core::hash::sha256_hex;
use ozchat_core::lru::CacheCaps;
use ozchat_core::message::value_as_int;
use ozchat_host::host::{Host, Mode};
use ozchat_host::mem::round3;
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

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

fn err_json(e: &CoreError) -> Value {
    json!({"ok": false, "error": {"name": "HostError", "code": e.code, "message": e.message}})
}

fn cmd_ingest(args: &[String]) -> i32 {
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(req_arg(args, "--data"));
    let t0 = Instant::now();
    let mut host = match Host::create(&corpus, &data, Mode::Fresh, CacheCaps::default()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let raw = fs::read(corpus.join("messages.jsonl")).expect("read corpus messages.jsonl");
    let mut pos = 0usize;
    let mut count = 0u64;
    while pos < raw.len() {
        let nl = raw[pos..].iter().position(|&b| b == b'\n').map(|p| p + pos);
        let end = nl.unwrap_or(raw.len());
        if end > pos {
            if let Err(e) = host.append_raw_line(&raw[pos..end]) {
                eprintln!("line {}: {e}", count + 1);
                return 1;
            }
            count += 1;
        }
        if nl.is_none() {
            break;
        }
        pos = end + 1;
    }
    let fin = match host.finalize() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let elapsed = round3(t0.elapsed().as_secs_f64() * 1000.0);
    let out = json!({
        "ok": true,
        "dataDir": data.display().to_string(),
        "ingestedMessages": count,
        "elapsedMs": elapsed,
        "finalize": fin,
        "corpusSha256": sha256_hex(&raw),
    });
    println!("{}", serde_json::to_string(&out).unwrap());
    0
}

fn max_messages_parsed(stats: &Value) -> u64 {
    stats
        .get("counters")
        .and_then(|c| c.get("maxMessagesParsedPerViewport"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

fn cmd_batch(args: &[String]) -> i32 {
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(req_arg(args, "--data"));
    let req_path = PathBuf::from(req_arg(args, "--requests"));
    let out_path = PathBuf::from(req_arg(args, "--out"));
    let mode = match arg(args, "--mode").as_deref().unwrap_or("open") {
        "open" => Mode::Open,
        "fresh" => Mode::Fresh,
        other => {
            eprintln!("unknown mode {other}");
            return 2;
        }
    };
    let mut host = match Host::create(&corpus, &data, mode, CacheCaps::default()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let f = File::open(&req_path).expect("open requests");
    let reader = BufReader::new(f);
    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut out = BufWriter::new(File::create(&out_path).expect("create out"));
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let v = json!({"ok": false, "error": {"code": "INVALID_ARGUMENT", "message": format!("bad request JSON: {e}")}});
                writeln!(out, "{}", serde_json::to_string(&v).unwrap()).unwrap();
                continue;
            }
        };
        let op = req.get("op").and_then(|v| v.as_str()).unwrap_or("viewport");
        let res: Value = match op {
            "viewport" => match host.render_viewport_values(
                req.get("channel"),
                req.get("scrollLine"),
                req.get("rows"),
                req.get("cols"),
            ) {
                Ok(r) => {
                    let text_json = serde_json::to_string(&r.text).unwrap();
                    let line = format!(
                        "{{\"ok\":true,\"text\":{},\"metrics\":{}}}",
                        text_json, r.metrics_json
                    );
                    writeln!(out, "{line}").unwrap();
                    continue;
                }
                Err(e) => err_json(&e),
            },
            "switch" => {
                let ch = req.get("channel").and_then(|v| v.as_str()).unwrap_or("");
                match host.switch_channel(ch) {
                    Ok(s) => json!({
                        "ok": true,
                        "channel": s.channel,
                        "messageCount": s.message_count,
                        "totalRows": s.total_rows,
                        "indexBytes": s.index_bytes,
                        "cold": s.cold,
                    }),
                    Err(e) => err_json(&e),
                }
            }
            "verify" => {
                let ch = req.get("channel").and_then(|v| v.as_str()).unwrap_or("");
                match host.verify_channel(ch) {
                    Ok(v) => {
                        let mut o = v;
                        o["ok"] = json!(true);
                        o
                    }
                    Err(e) => err_json(&e),
                }
            }
            "stats" => {
                let mut s = host.get_stats();
                s["ok"] = json!(true);
                s
            }
            other => {
                json!({"ok": false, "error": {"code": "INVALID_ARGUMENT", "message": format!("unknown op {other}")}})
            }
        };
        writeln!(out, "{}", serde_json::to_string(&res).unwrap()).unwrap();
    }
    out.flush().unwrap();
    let stats = host.get_stats();
    println!(
        "{}",
        serde_json::to_string(&json!({"ok": true, "maxMessagesParsedPerViewport": max_messages_parsed(&stats), "stats": stats})).unwrap()
    );
    0
}

fn cmd_parity(args: &[String]) -> i32 {
    let corpus = PathBuf::from(req_arg(args, "--corpus"));
    let data = PathBuf::from(req_arg(args, "--data"));
    let cases_path = PathBuf::from(req_arg(args, "--cases"));
    let out_path = PathBuf::from(req_arg(args, "--out"));
    let mut host = match Host::create(&corpus, &data, Mode::Open, CacheCaps::default()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let f = File::open(&cases_path).expect("open cases");
    let start = Instant::now();
    let mut checked = 0u64;
    let mut text_matched = 0u64;
    let mut metrics_matched = 0u64;
    let mut mismatches: Vec<Value> = Vec::new();
    let mut by_channel: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut by_tag: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut unicode_sweep_cases = 0u64;
    let mut unicode_sweep_matched = 0u64;
    let mut max_parsed = 0u64;
    let mut total_parsed = 0u64;
    let mut disk_reads = 0u64;
    let mut disk_bytes = 0u64;
    for line in BufReader::new(f).lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let c: Value = serde_json::from_str(&line).expect("case json");
        let channel = c["channel"].as_str().unwrap_or("");
        let scroll = c["scrollLine"].as_i64().unwrap_or(0);
        let rows = c["rows"].as_i64().unwrap_or(0);
        let cols = c["cols"].as_i64().unwrap_or(0);
        let exp_text = c["textSha256"].as_str().unwrap_or("");
        let exp_metrics = c["metricsSha256"].as_str().unwrap_or("");
        let tag = c["tag"].as_str().unwrap_or("unknown");
        let before = host.get_stats();
        let bp = before
            .pointer("/counters/parsedMessages")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let r = host.render_viewport(channel, scroll, rows, cols);
        let after = host.get_stats();
        let ap = after
            .pointer("/counters/parsedMessages")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let parsed_this = ap.saturating_sub(bp);
        max_parsed = max_parsed.max(parsed_this);
        total_parsed += parsed_this;
        disk_reads = after
            .pointer("/counters/diskReads")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        disk_bytes = after
            .pointer("/counters/diskBytesRead")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        checked += 1;
        let ent = by_channel
            .entry(channel.to_string())
            .or_insert_with(|| json!({"cases": 0, "matched": 0}));
        ent["cases"] = json!(ent["cases"].as_u64().unwrap_or(0) + 1);
        let tent = by_tag
            .entry(tag.to_string())
            .or_insert_with(|| json!({"cases": 0, "matched": 0}));
        tent["cases"] = json!(tent["cases"].as_u64().unwrap_or(0) + 1);
        match r {
            Ok(r) => {
                let got_text = sha256_hex(r.text.as_bytes());
                let got_metrics = sha256_hex(r.metrics_json.as_bytes());
                let text_ok = got_text == exp_text;
                let metrics_ok = got_metrics == exp_metrics;
                if text_ok {
                    text_matched += 1;
                }
                if metrics_ok {
                    metrics_matched += 1;
                }
                if text_ok && metrics_ok {
                    ent["matched"] = json!(ent["matched"].as_u64().unwrap_or(0) + 1);
                    tent["matched"] = json!(tent["matched"].as_u64().unwrap_or(0) + 1);
                } else if mismatches.len() < 20 {
                    let first_line = r.text.split('\n').next().unwrap_or("");
                    mismatches.push(json!({
                        "channel": channel, "scrollLine": scroll, "rows": rows, "cols": cols, "tag": tag,
                        "textMatch": text_ok, "metricsMatch": metrics_ok,
                        "expectedTextSha256": exp_text, "actualTextSha256": got_text,
                        "expectedMetricsSha256": exp_metrics, "actualMetricsSha256": got_metrics,
                        "actualTextBytes": r.text.len(), "actualMetrics": r.metrics_json,
                        "firstLine": first_line.chars().take(160).collect::<String>(),
                    }));
                }
                if channel == "unicode-zoo" && tag == "unicode-exhaustive" {
                    unicode_sweep_cases += 1;
                    if text_ok && metrics_ok {
                        unicode_sweep_matched += 1;
                    }
                }
            }
            Err(e) => {
                if mismatches.len() < 20 {
                    mismatches.push(json!({
                        "channel": channel, "scrollLine": scroll, "rows": rows, "cols": cols, "tag": tag,
                        "error": {"code": e.code, "message": e.message}
                    }));
                }
            }
        }
    }
    let elapsed = round3(start.elapsed().as_secs_f64() * 1000.0);
    let all_equal = checked == text_matched && checked == metrics_matched && mismatches.is_empty();
    let stats = host.get_stats();
    let out = json!({
        "generatedBy": "ozchat parity (native candidate)",
        "variant": "native-optimized",
        "cases": checked,
        "textMatched": text_matched,
        "metricsMatched": metrics_matched,
        "mismatches": mismatches,
        "allEqual": all_equal,
        "elapsedMs": elapsed,
        "byChannel": Value::Object(by_channel),
        "tags": Value::Object(by_tag),
        "exhaustiveUnicodeSweep": {
            "channel": "unicode-zoo",
            "everyScrollLine": true,
            "rows": 24,
            "cols": 48,
            "cases": unicode_sweep_cases,
            "matched": unicode_sweep_matched,
        },
        "hostCounters": {
            "maxMessagesParsedPerViewport": max_parsed,
            "totalMessagesParsed": total_parsed,
            "diskReads": disk_reads,
            "diskBytesRead": disk_bytes,
            "viewportCalls": stats.pointer("/counters/viewportCalls").cloned().unwrap_or(json!(0)),
        },
    });
    write_json(&out_path, &out);
    println!(
        "parity: cases={checked} textMatched={text_matched} metricsMatched={metrics_matched} allEqual={all_equal} maxParsedPerViewport={max_parsed} elapsedMs={elapsed}"
    );
    if all_equal {
        0
    } else {
        1
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: ozchat <ingest|batch|parity|check-expected|bench|cold-open|controls|concurrency|worker|version> ...");
        std::process::exit(2);
    }
    let cmd = args[1].as_str();
    let rest = &args[2..];
    let code = match cmd {
        "ingest" => cmd_ingest(rest),
        "batch" => cmd_batch(rest),
        "parity" => cmd_parity(rest),
        "check-expected" => {
            let corpus = PathBuf::from(req_arg(rest, "--corpus"));
            let data = PathBuf::from(req_arg(rest, "--data"));
            let expected = PathBuf::from(req_arg(rest, "--expected"));
            let out = arg(rest, "--out");
            let mode = match arg(rest, "--mode").as_deref().unwrap_or("open") {
                "open" => Mode::Open,
                "fresh" => Mode::Fresh,
                other => {
                    eprintln!("unknown mode {other}");
                    return;
                }
            };
            let mut host = Host::create(&corpus, &data, mode, CacheCaps::default()).expect("host");
            let v = ozchat_host::bench::check_expected(&mut host, &expected);
            match out {
                Some(p) => write_json(Path::new(&p), &v),
                None => println!("{}", serde_json::to_string(&v).unwrap()),
            }
            if v.pointer("/allMatched").and_then(|x| x.as_bool()) == Some(true) {
                0
            } else {
                1
            }
        }
        "bench" => ozchat_host::bench::cmd_bench(rest),
        "cold-open" => ozchat_host::bench::cmd_cold_open(rest),
        "controls" => ozchat_host::controls::cmd_controls(rest),
        "concurrency" => ozchat_host::concurrency::cmd_concurrency(rest),
        "worker" => ozchat_host::concurrency::cmd_worker(rest),
        "version" => {
            println!(
                "{}",
                serde_json::to_string(&json!({
                    "binary": "ozchat",
                    "version": env!("CARGO_PKG_VERSION"),
                    "rustc": env!("OZCHAT_RUSTC_VERSION"),
                }))
                .unwrap()
            );
            0
        }
        other => {
            eprintln!("unknown command {other}");
            2
        }
    };
    std::process::exit(code);
}

// keep value_as_int referenced for future tooling without warnings
#[allow(dead_code)]
fn _unused(v: &Value) -> Option<i64> {
    value_as_int(v)
}
