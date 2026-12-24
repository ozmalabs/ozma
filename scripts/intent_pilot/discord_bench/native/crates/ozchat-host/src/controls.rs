//! Negative and corruption controls (argument, atomic ingest, laziness and on-disk tampering).
use crate::host::{load_meta_from_corpus, Host, Mode};
use ozchat_core::engine_eager::EagerEngine;
use ozchat_core::engine_lazy::{SwitchResult, ViewportResult};
use ozchat_core::error::*;
use ozchat_core::lru::CacheCaps;
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub trait ControlsHost {
    fn c_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult>;
    fn c_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult>;
    fn c_switch(&mut self, channel: &str) -> CoreResult<SwitchResult>;
    fn c_stats(&self) -> Value;
}

impl ControlsHost for Host {
    fn c_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport(channel, scroll_line, rows, cols)
    }
    fn c_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport_values(channel_v, scroll_v, rows_v, cols_v)
    }
    fn c_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch_channel(channel)
    }
    fn c_stats(&self) -> Value {
        self.get_stats()
    }
}

impl ControlsHost for EagerEngine {
    fn c_render(
        &mut self,
        channel: &str,
        scroll_line: i64,
        rows: i64,
        cols: i64,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport(channel, scroll_line, rows, cols)
    }
    fn c_render_values(
        &mut self,
        channel_v: Option<&Value>,
        scroll_v: Option<&Value>,
        rows_v: Option<&Value>,
        cols_v: Option<&Value>,
    ) -> CoreResult<ViewportResult> {
        self.render_viewport_values(channel_v, scroll_v, rows_v, cols_v)
    }
    fn c_switch(&mut self, channel: &str) -> CoreResult<SwitchResult> {
        self.switch_channel(channel)
    }
    fn c_stats(&self) -> Value {
        self.stats_json()
    }
}

fn catch_result<T>(r: CoreResult<T>) -> (bool, Option<String>, String) {
    match r {
        Ok(_) => (false, None, String::new()),
        Err(e) => (true, Some(e.code.to_string()), e.message),
    }
}

fn result_from(
    name: &str,
    expected: &str,
    thrown: bool,
    code: Option<String>,
    message: String,
) -> Value {
    let pass = thrown && code.as_deref() == Some(expected);
    json!({
        "name": name,
        "expectedCode": expected,
        "actualCode": code,
        "threw": thrown,
        "pass": pass,
        "message": message,
    })
}

fn common_argument_controls<C: ControlsHost + ?Sized>(
    host: &mut C,
    channel_info: &[Value],
) -> Vec<Value> {
    let primary = &channel_info[0];
    let pid = primary["id"].as_str().unwrap_or("general").to_string();
    let prows = primary["rows"].as_u64().unwrap_or(0) as i64;
    let mut out: Vec<Value> = Vec::new();

    let (t, c, m) = catch_result(host.c_render("no-such-channel", 0, 36, 80));
    out.push(result_from(
        "render_unknown_channel",
        "UNKNOWN_CHANNEL",
        t,
        c,
        m,
    ));
    let (t, c, m) = catch_result(host.c_switch("no-such-channel"));
    out.push(result_from(
        "switch_unknown_channel",
        "UNKNOWN_CHANNEL",
        t,
        c,
        m,
    ));
    let (t, c, m) = catch_result(host.c_switch("../general"));
    out.push(result_from(
        "switch_path_traversal_channel",
        "INVALID_CHANNEL",
        t,
        c,
        m,
    ));
    let (t, c, m) = catch_result(host.c_render("../general", 0, 36, 80));
    out.push(result_from(
        "render_path_traversal_channel",
        "INVALID_CHANNEL",
        t,
        c,
        m,
    ));
    let (t, c, m) = catch_result(host.c_render(&pid, -1, 36, 80));
    out.push(result_from("scroll_negative", "RANGE_SCROLL", t, c, m));
    let (t, c, m) = catch_result(host.c_render(&pid, prows, 36, 80));
    out.push(result_from("scroll_at_total_rows", "RANGE_SCROLL", t, c, m));
    let (t, c, m) = catch_result(host.c_render(&pid, prows + 1000, 36, 80));
    out.push(result_from(
        "scroll_past_total_rows",
        "RANGE_SCROLL",
        t,
        c,
        m,
    ));
    let ch_val = Value::String(pid.clone());
    let bad_scroll = serde_json::from_str::<Value>("1.5").unwrap();
    let r36 = json!(36);
    let r80 = json!(80);
    let (t, c, m) = catch_result(host.c_render_values(
        Some(&ch_val),
        Some(&bad_scroll),
        Some(&r36),
        Some(&r80),
    ));
    out.push(result_from(
        "scroll_not_integer",
        "INVALID_ARGUMENT",
        t,
        c,
        m,
    ));
    let (t, c, m) = catch_result(host.c_render(&pid, 0, 0, 80));
    out.push(result_from("rows_zero", "INVALID_ARGUMENT", t, c, m));
    let (t, c, m) = catch_result(host.c_render(&pid, 0, 201, 80));
    out.push(result_from("rows_too_large", "INVALID_ARGUMENT", t, c, m));
    let (t, c, m) = catch_result(host.c_render(&pid, 0, 36, 7));
    out.push(result_from("cols_too_small", "INVALID_ARGUMENT", t, c, m));
    let (t, c, m) = catch_result(host.c_render(&pid, 0, 36, 401));
    out.push(result_from("cols_too_large", "INVALID_ARGUMENT", t, c, m));

    // Channel switch round trip: every channel, twice, with viewport digest preserved.
    let mut digests: Vec<(String, String, String)> = Vec::new();
    let mut switch_ok = true;
    let mut digest_ok = true;
    let mut cold_loads = 0u64;
    let mut warm_switches = 0u64;
    let mut details: Vec<Value> = Vec::new();
    for round in 0..2 {
        for ci in channel_info {
            let id = ci["id"].as_str().unwrap_or("");
            let msgs = ci["messages"].as_u64().unwrap_or(0);
            let rows = ci["rows"].as_u64().unwrap_or(0);
            match host.c_switch(id) {
                Ok(sw) => {
                    if sw.channel != id
                        || sw.message_count as u64 != msgs
                        || sw.total_rows as u64 != rows
                    {
                        switch_ok = false;
                    }
                    if sw.cold {
                        cold_loads += 1;
                    } else {
                        warm_switches += 1;
                    }
                    let first = host.c_render(id, 0, 36, 80);
                    let last = host.c_render(id, rows as i64 - 1, 36, 80);
                    match (first, last) {
                        (Ok(f), Ok(l)) => {
                            if round == 0 {
                                digests.push((id.to_string(), f.digest.clone(), l.digest.clone()));
                            } else if let Some(prev) = digests.iter().find(|d| d.0 == id) {
                                if prev.1 != f.digest || prev.2 != l.digest {
                                    digest_ok = false;
                                }
                            } else {
                                digest_ok = false;
                            }
                        }
                        _ => {
                            digest_ok = false;
                        }
                    }
                    details.push(json!({
                        "round": round, "channel": id, "cold": sw.cold,
                        "totalRows": sw.total_rows, "indexBytes": sw.index_bytes,
                    }));
                }
                Err(_) => {
                    switch_ok = false;
                }
            }
        }
    }
    out.push(json!({
        "name": "channel_switch_round_trip",
        "pass": switch_ok && digest_ok,
        "switchOk": switch_ok,
        "digestOk": digest_ok,
        "coldLoads": cold_loads,
        "warmSwitches": warm_switches,
        "details": details,
    }));
    out
}

fn base_msg() -> Value {
    json!({"id": "m000001", "channel": "general", "ts": 1767600000000i64, "author": "u_aria", "kind": "plain", "text": "hello world"})
}

fn bad_cases() -> Vec<(&'static str, Value)> {
    let base = base_msg();
    let mut out: Vec<(&'static str, Value)> = Vec::new();
    let mut m = base.clone();
    m["text"] = json!("dup");
    out.push(("duplicate_id", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["channel"] = json!("nope");
    out.push(("unknown_channel", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["author"] = json!("u_ghost");
    out.push(("unknown_author", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("poll");
    m["text"] = json!("x");
    out.push(("invalid_kind", m));
    out.push((
        "missing_text",
        json!({"id": "m000002", "channel": "general", "ts": 1767600000000i64, "author": "u_aria", "kind": "plain"}),
    ));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["extra"] = json!(true);
    out.push(("unexpected_field", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["text"] = json!("bad\u{0007}bell");
    out.push(("control_char_text", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("code");
    m["text"] = json!("");
    m["code"] = json!({"lang": "brainfuck", "source": "+++"});
    out.push(("bad_code_lang", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("code");
    let src: Vec<String> = (0..61).map(|i| format!("x{i}")).collect();
    m["code"] = json!({"lang": "js", "source": src.join("\n")});
    out.push(("code_too_many_lines", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("embed");
    out.push(("embed_missing", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("embed");
    let fields: Vec<Value> = (0..7).map(|_| json!({"name": "n", "value": "v"})).collect();
    m["embed"] = json!({"title": "t", "fields": fields});
    out.push(("embed_too_many_fields", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("attachment");
    m["attachments"] = json!([{"name": "a.png", "mime": "image/png", "size": 100}]);
    out.push(("image_attachment_missing_dims", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["kind"] = json!("attachment");
    m["attachments"] = json!([{"name": "../a.txt", "mime": "text/plain", "size": 100}]);
    out.push(("attachment_path_separator", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["text"] = json!("reply");
    m["reply_to"] = json!("m999999");
    out.push(("reply_to_unknown", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["text"] = json!("reply");
    m["reply_to"] = json!("m000002");
    out.push(("reply_to_self", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["reactions"] = json!({"👍": 0});
    out.push(("reaction_zero_count", m));
    let mut m = base.clone();
    m["id"] = json!("m000002");
    m["ts"] = json!(-5);
    out.push(("bad_ts", m));
    out
}

fn ingest_validation_controls(variant: &str, corpus: &Path, work_root: &Path) -> Value {
    let meta = load_meta_from_corpus(corpus).expect("meta");
    let base = base_msg();
    let mut cases: Vec<Value> = Vec::new();
    if variant == "eager" {
        let mut tiny = EagerEngine::new(meta);
        if let Err(e) = tiny.append_value(&base) {
            return json!({"name": "ingest_validation_atomic", "variant": variant, "pass": false, "baseMessageCount": 0, "cases": [{"name": "base_append", "pass": false, "error": e.message}]});
        }
        let snapshot = |h: &EagerEngine| -> Value {
            let s = h.stats_json();
            json!({"messages": s["retained"]["messages"], "rows": s["retained"]["renderedRows"]})
        };
        let before = snapshot(&tiny);
        for (name, bad) in bad_cases() {
            let r = tiny.append_value(&bad);
            let after = snapshot(&tiny);
            let (thrown, code, message) = catch_result(r);
            let unchanged = before == after;
            let expected = if name == "unknown_channel" {
                "UNKNOWN_CHANNEL"
            } else {
                "INVALID_MESSAGE"
            };
            let mut v = result_from(&format!("append_{name}"), expected, thrown, code, message);
            v["unchanged"] = json!(unchanged);
            let pass = v["pass"].as_bool().unwrap_or(false) && unchanged;
            v["pass"] = json!(pass);
            cases.push(v);
        }
        let base_count = tiny
            .finalize()
            .map(|f| f["totalMessages"].as_u64().unwrap_or(0))
            .unwrap_or(0);
        tiny.close();
        let pass = cases.iter().all(|c| c["pass"].as_bool() == Some(true));
        json!({"name": "ingest_validation_atomic", "variant": variant, "pass": pass, "baseMessageCount": base_count, "cases": cases})
    } else {
        let tiny_dir = work_root.join("ingest-controls-optimized");
        let _ = fs::remove_dir_all(&tiny_dir);
        let mut tiny =
            Host::create(corpus, &tiny_dir, Mode::Fresh, CacheCaps::default()).expect("tiny host");
        let general_log = tiny_dir.join("t").join("general.log");
        if let Err(e) = tiny.append_value(&base) {
            return json!({"name": "ingest_validation_atomic", "variant": variant, "pass": false, "baseMessageCount": 0, "cases": [{"name": "base_append", "pass": false, "error": e.message}]});
        }
        let snapshot = |h: &Host, p: &Path| -> Value {
            let s = h.get_stats();
            let bytes = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            json!({"messages": s["counters"]["parsedMessages"], "fileBytes": bytes})
        };
        let before = snapshot(&tiny, &general_log);
        for (name, bad) in bad_cases() {
            let r = tiny.append_value(&bad);
            let after = snapshot(&tiny, &general_log);
            let (thrown, code, message) = catch_result(r);
            let unchanged = before == after;
            let expected = if name == "unknown_channel" {
                "UNKNOWN_CHANNEL"
            } else {
                "INVALID_MESSAGE"
            };
            let mut v = result_from(&format!("append_{name}"), expected, thrown, code, message);
            v["unchanged"] = json!(unchanged);
            let pass = v["pass"].as_bool().unwrap_or(false) && unchanged;
            v["pass"] = json!(pass);
            cases.push(v);
        }
        let other = json!({"id": "m000003", "channel": "dev", "ts": 1767600001000i64, "author": "u_blake", "kind": "plain", "text": "other channel", "reply_to": "m000001"});
        let (t, c, m) = catch_result(tiny.append_value(&other));
        cases.push(result_from(
            "append_cross_channel_reply",
            "INVALID_MESSAGE",
            t,
            c,
            m,
        ));
        tiny.close();
        let pass = cases.iter().all(|c| c["pass"].as_bool() == Some(true));
        json!({"name": "ingest_validation_atomic", "variant": variant, "pass": pass, "baseMessageCount": 1, "cases": cases})
    }
}

fn copy_tree(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let _ = fs::create_dir_all(dst);
    if let Ok(rd) = fs::read_dir(src) {
        for ent in rd.flatten() {
            let s = ent.path();
            let d = dst.join(ent.file_name());
            if s.is_dir() {
                copy_tree(&s, &d);
            } else {
                let _ = fs::copy(&s, &d);
            }
        }
    }
}

fn copy_for(root: &Path, data: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    copy_tree(data, &dir);
    dir
}

fn open_and_switch_err(corpus: &Path, dir: &Path, ch: &str) -> (bool, Option<String>, String) {
    match Host::create(corpus, dir, Mode::Open, CacheCaps::default()) {
        Ok(mut h) => {
            let res = h.switch_channel(ch);
            let out = catch_result(res);
            h.close();
            out
        }
        Err(e) => (true, Some(e.code.to_string()), e.message),
    }
}

fn open_err(corpus: &Path, dir: &Path) -> (bool, Option<String>, String) {
    match Host::create(corpus, dir, Mode::Open, CacheCaps::default()) {
        Ok(mut h) => {
            h.close();
            (false, None, String::new())
        }
        Err(e) => (true, Some(e.code.to_string()), e.message),
    }
}

fn read_index_info(path: &Path) -> (usize, u64, Vec<u32>, Vec<u32>, Vec<u32>) {
    let raw = fs::read(path).expect("index");
    let u32_at = |off: usize| -> u32 {
        u32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
    };
    let n = u32_at(12) as usize;
    let total_rows = u32_at(16) as u64;
    let base = 28usize;
    let mut offsets = Vec::with_capacity(n);
    let mut lengths = Vec::with_capacity(n);
    let mut row_starts = Vec::with_capacity(n + 1);
    for i in 0..n {
        offsets.push(u32_at(base + i * 4));
        lengths.push(u32_at(base + n * 4 + i * 4));
        row_starts.push(u32_at(base + n * 4 + n * 4 + i * 4));
    }
    row_starts.push(u32_at(base + n * 4 + n * 4 + n * 4));
    (n, total_rows, offsets, lengths, row_starts)
}

fn flip_byte(path: &Path, offset: u64) {
    let mut f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open for flip");
    f.seek(SeekFrom::Start(offset)).expect("seek");
    let mut b = [0u8; 1];
    f.read_exact(&mut b).expect("read byte");
    b[0] = if b[0] == b'A' { b'B' } else { b'A' };
    f.seek(SeekFrom::Start(offset)).expect("seek2");
    f.write_all(&b).expect("write byte");
}

fn corruption_controls(
    corpus: &Path,
    data: &Path,
    work_root: &Path,
    channel_info: &[Value],
) -> Value {
    let root = work_root.join("corrupt");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::create_dir_all(&root);
    let mut cases: Vec<Value> = Vec::new();

    // 1. Record-level corruption stays lazy and is detected on read.
    {
        let ch = "random";
        let (n, total_rows, offsets, lengths, row_starts) =
            read_index_info(&data.join("i").join("random.idx"));
        let target_idx = (n as f64 * 0.8).floor() as usize;
        let row = row_starts[target_idx] as i64;
        let dir = copy_for(&root, data, "transcript_flip_record");
        let p = dir.join("t").join("random.log");
        let off = offsets[target_idx] as u64 + (lengths[target_idx] / 2) as u64;
        flip_byte(&p, off);
        let mut host =
            Host::create(corpus, &dir, Mode::Open, CacheCaps::default()).expect("open copy");
        let sw_ok = match host.switch_channel(ch) {
            Ok(sw) => sw.message_count == n && sw.total_rows as u64 == total_rows,
            Err(_) => false,
        };
        let (untouched_ok, untouched_digest) = match host.render_viewport(ch, 0, 36, 80) {
            Ok(r) => (
                r.total_rows as u64 == total_rows,
                r.digest[..16].to_string(),
            ),
            Err(_) => (false, String::new()),
        };
        let (threw, code, message) = catch_result(host.render_viewport(ch, row, 36, 80));
        let (full_threw, full_code, _) = catch_result(host.verify_channel(ch));
        let full_verify_pass = full_threw && full_code.as_deref() == Some("CORRUPT_TRANSCRIPT");
        let pass = sw_ok
            && untouched_ok
            && threw
            && code.as_deref() == Some("CORRUPT_RECORD")
            && full_verify_pass;
        host.close();
        cases.push(json!({
            "name": "transcript_flip_record",
            "pass": pass,
            "expectedCode": "CORRUPT_RECORD",
            "actualCode": code,
            "lazyViewportOk": untouched_ok,
            "untouchedDigest": untouched_digest,
            "fullVerifyCode": full_code,
            "fullVerifyPass": full_verify_pass,
            "message": message,
            "targetIndex": target_idx,
            "targetRow": row,
        }));
    }
    // 2. Truncated transcript fails at switch (size vs manifest).
    {
        let dir = copy_for(&root, data, "transcript_truncate");
        let p = dir.join("t").join("media.log");
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("open trunc");
        f.set_len(size.saturating_sub(17)).expect("truncate");
        let (t, c, m) = open_and_switch_err(corpus, &dir, "media");
        cases.push(result_from(
            "transcript_truncate",
            "CORRUPT_TRANSCRIPT",
            t,
            c,
            m,
        ));
    }
    // 3. Missing transcript file.
    {
        let dir = copy_for(&root, data, "transcript_missing");
        let _ = fs::remove_file(dir.join("t").join("media.log"));
        let (t, c, m) = open_and_switch_err(corpus, &dir, "media");
        cases.push(result_from(
            "transcript_missing",
            "CORRUPT_TRANSCRIPT",
            t,
            c,
            m,
        ));
    }
    // 4. Index file corruption: flip a byte in the offset array.
    {
        let dir = copy_for(&root, data, "index_flip_byte");
        flip_byte(&dir.join("i").join("dev.idx"), (28 + 4 * 10) as u64);
        let (t, c, m) = open_and_switch_err(corpus, &dir, "dev");
        cases.push(result_from("index_flip_byte", "CORRUPT_INDEX", t, c, m));
    }
    // 5. Index truncated.
    {
        let dir = copy_for(&root, data, "index_truncate");
        let p = dir.join("i").join("dev.idx");
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .expect("open trunc");
        f.set_len(size.saturating_sub(8)).expect("truncate");
        let (t, c, m) = open_and_switch_err(corpus, &dir, "dev");
        cases.push(result_from("index_truncate", "CORRUPT_INDEX", t, c, m));
    }
    // 6. Index swapped with another channel's index.
    {
        let dir = copy_for(&root, data, "index_swapped");
        let _ = fs::copy(
            dir.join("i").join("general.idx"),
            dir.join("i").join("random.idx"),
        );
        let (t, c, m) = open_and_switch_err(corpus, &dir, "random");
        cases.push(result_from("index_swapped", "CORRUPT_INDEX", t, c, m));
    }
    // 7. Manifest corrupted JSON.
    {
        let dir = copy_for(&root, data, "manifest_bad_json");
        let _ = fs::write(dir.join("manifest.json"), "{ not valid json");
        let (t, c, m) = open_err(corpus, &dir);
        cases.push(result_from(
            "manifest_bad_json",
            "CORRUPT_MANIFEST",
            t,
            c,
            m,
        ));
    }
    // 8. Manifest missing a channel entry.
    {
        let dir = copy_for(&root, data, "manifest_missing_channel");
        let p = dir.join("manifest.json");
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(mut v) = serde_json::from_str::<Value>(&raw) {
                if let Some(chs) = v.get_mut("channels").and_then(|c| c.as_object_mut()) {
                    chs.remove("dev");
                }
                let _ = fs::write(&p, serde_json::to_string(&v).unwrap_or_default());
            }
        }
        let (t, c, m) = open_err(corpus, &dir);
        cases.push(result_from(
            "manifest_missing_channel",
            "CORRUPT_MANIFEST",
            t,
            c,
            m,
        ));
    }
    // 9. Clean reopen sanity.
    {
        let dir = copy_for(&root, data, "clean_reopen");
        let mut host =
            Host::create(corpus, &dir, Mode::Open, CacheCaps::default()).expect("open clean");
        let expected_rows = channel_info
            .iter()
            .find(|c| c["id"].as_str() == Some("unicode-zoo"))
            .and_then(|c| c["rows"].as_u64())
            .unwrap_or(0);
        let ok = match host.render_viewport("unicode-zoo", (expected_rows / 3) as i64, 36, 64) {
            Ok(r) => {
                let digest_ok =
                    r.digest.len() == 64 && r.digest.chars().all(|c| c.is_ascii_hexdigit());
                let rows_ok = r.total_rows as u64 == expected_rows;
                host.close();
                json!({"ok": rows_ok && digest_ok, "digest": r.digest, "totalRows": r.total_rows, "expectedRows": expected_rows})
            }
            Err(e) => json!({"ok": false, "error": e.message}),
        };
        let pass = ok["ok"].as_bool() == Some(true)
            && ok["totalRows"].as_u64() == Some(expected_rows)
            && ok["digest"]
                .as_str()
                .map(|d| d.len() == 64)
                .unwrap_or(false);
        cases.push(json!({"name": "clean_reopen_sanity", "pass": pass, "digest": ok["digest"], "totalRows": ok["totalRows"]}));
    }
    let pass = cases
        .iter()
        .filter(|c| c["name"].as_str() != Some("clean_reopen_sanity"))
        .all(|c| c["pass"].as_bool() == Some(true));
    json!({"name": "corruption_controls", "pass": pass, "cases": cases})
}

pub fn run_controls(
    variant: &str,
    corpus: &Path,
    data: Option<&Path>,
    work_root: &Path,
    channel_info: &[Value],
    main: &mut dyn ControlsHost,
) -> Value {
    let _ = fs::create_dir_all(work_root);
    let arg_controls = common_argument_controls(main, channel_info);
    let ingest = ingest_validation_controls(variant, corpus, work_root);
    let corruption = if variant == "optimized" {
        Some(corruption_controls(
            corpus,
            data.expect("data dir for optimized controls"),
            work_root,
            channel_info,
        ))
    } else {
        None
    };
    let arg_pass = arg_controls
        .iter()
        .all(|c| c["pass"].as_bool() == Some(true));
    let ingest_pass = ingest["pass"].as_bool() == Some(true);
    let corrupt_pass = corruption
        .as_ref()
        .map(|c| c["pass"].as_bool() == Some(true))
        .unwrap_or(true);
    json!({
        "variant": variant,
        "pass": arg_pass && ingest_pass && corrupt_pass,
        "argumentAndSwitchControls": arg_controls,
        "ingestValidation": ingest,
        "corruption": corruption,
    })
}

pub fn cmd_controls(args: &[String]) -> i32 {
    let get = |name: &str, fallback: &str| -> String {
        let mut i = 0;
        while i < args.len() {
            if args[i] == name && i + 1 < args.len() {
                return args[i + 1].clone();
            }
            i += 1;
        }
        fallback.to_string()
    };
    let corpus = PathBuf::from(get("--corpus", ""));
    let data = PathBuf::from(get("--data", ""));
    let out = PathBuf::from(get("--out", "results/controls.json"));
    let work = PathBuf::from(get(
        "--work",
        "/tmp/opencode/ozma-discord-native/controls-standalone",
    ));
    let mut host = match Host::create(&corpus, &data, Mode::Open, CacheCaps::default()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("open failed: {e}");
            return 1;
        }
    };
    let stats = host.get_stats();
    let mut channel_info: Vec<Value> = Vec::new();
    if let Some(arr) = stats.pointer("/disk/channels").and_then(|v| v.as_array()) {
        for c in arr {
            channel_info.push(json!({
                "id": c["id"],
                "messages": c["messages"],
                "rows": c["totalRows"],
            }));
        }
    }
    let result = run_controls(
        "optimized",
        &corpus,
        Some(&data),
        &work,
        &channel_info,
        &mut host,
    );
    host.close();
    if let Some(parent) = out.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut s = serde_json::to_string_pretty(&result).unwrap_or_default();
    s.push('\n');
    let _ = fs::write(&out, s);
    let pass = result["pass"].as_bool().unwrap_or(false);
    println!("controls: pass={pass} -> {}", out.display());
    if pass {
        0
    } else {
        1
    }
}
