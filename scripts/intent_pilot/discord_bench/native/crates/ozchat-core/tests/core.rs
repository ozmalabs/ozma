use ozchat_core::crc32::crc32;
use ozchat_core::engine_eager::EagerEngine;
use ozchat_core::engine_lazy::{LazyEngine, MemSource, TranscriptSource};
use ozchat_core::error::*;
use ozchat_core::hash::{fnv1a_utf16, sha256_hex};
use ozchat_core::index::{build_index, encode_id, parse_validated, IndexView};
use ozchat_core::lru::{ByteLru, CacheCaps};
use ozchat_core::manifest::{ChannelManifest, Manifest, FORMAT};
use ozchat_core::message::{parse_message_json, parse_message_value};
use ozchat_core::meta::Meta;
use ozchat_core::render::*;
use ozchat_core::width::{clip_row, code_point_width, display_width};
use serde_json::{json, Value};
use std::collections::HashMap;

fn meta() -> Meta {
    let channels =
        r#"[{"id":"general","name":"general","topic":"t"},{"id":"dev","name":"dev","topic":"d"}]"#;
    let users = r#"[{"id":"u_aria","handle":"aria","bot":false},{"id":"u_blake","handle":"blake","bot":true}]"#;
    Meta::from_json_str(channels, users).unwrap()
}

fn base() -> Value {
    json!({"id":"m000001","channel":"general","ts":1767600000637i64,"author":"u_aria","kind":"plain","text":"hello world"})
}

#[test]
fn width_and_clip_match_contract() {
    assert_eq!(code_point_width('a' as u32), 1);
    assert_eq!(code_point_width('一' as u32), 2);
    assert_eq!(code_point_width('\u{0301}' as u32), 0);
    assert_eq!(code_point_width('🚀' as u32), 2);
    assert_eq!(display_width("a\u{0301}🚀一"), 5);
    let c = clip_row("abcdefghij", 8);
    assert!(c.clipped);
    assert_eq!(c.text, "abcdefg…");
    assert_eq!(c.cells, 8);
    let c = clip_row("一二三四五", 8);
    assert!(c.clipped);
    assert_eq!(c.text, "一二三…");
    assert_eq!(c.cells, 7);
    let c = clip_row("abc", 8);
    assert!(!c.clipped);
    assert_eq!(c.text, "abc");
    assert_eq!(c.cells, 3);
    let c = clip_row("abc\u{0301}def", 4);
    assert!(c.clipped);
    assert_eq!(c.text, "abc\u{0301}…");
}

#[test]
fn format_bytes_js_to_fixed_ties() {
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(1280), "1.3 KiB"); // 1.25 -> JS toFixed(1) = 1.3
    assert_eq!(format_bytes(1536), "1.5 KiB");
    assert_eq!(format_bytes(1048576), "1.0 MiB");
    assert_eq!(format_bytes(1024u64 * 1024 * 1024 * 1024), "1.0 TiB");
    assert_eq!(format_bytes(1024u64 * 1024 - 1), "1024.0 KiB");
}

#[test]
fn time_hash_crc_vectors() {
    assert_eq!(format_time(0), "00:00");
    assert_eq!(format_time(3_600_000), "01:00");
    assert_eq!(format_time(86_399_999), "23:59");
    assert_eq!(fnv1a_utf16("a"), 0xe40c_292c);
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

#[test]
fn inline_and_code_highlight() {
    let m = meta();
    let spans = inline_spans(
        "**bold** *it* ~~st~~ `code` [x](http://y) <@u_aria> <@!u_blake> <#dev>",
        &m,
    );
    let joined: String = spans.iter().map(|s| s.text.clone()).collect();
    assert_eq!(joined, "bold it st code x (http://y) @aria @blake #dev");
    let styles: Vec<String> = spans
        .iter()
        .map(|s| format!("{:?}:{}", s.style, s.text))
        .collect();
    assert!(styles.contains(&"Bold:bold".to_string()));
    assert!(styles.contains(&"Italic:it".to_string()));
    assert!(styles.contains(&"Strike:st".to_string()));
    assert!(styles.contains(&"Code:code".to_string()));
    assert!(styles.contains(&"Link:x".to_string()));
    assert!(styles.contains(&"Url:http://y".to_string()));
    assert!(styles.contains(&"Mention:@aria".to_string()));
    assert!(styles.contains(&"Mention:@blake".to_string()));
    assert!(styles.contains(&"Channel:#dev".to_string()));
    let hl = highlight_line("const x = 42; // hi", "js");
    let txt: String = hl.iter().map(|s| s.text.clone()).collect();
    assert_eq!(txt, "const x = 42; // hi");
    assert_eq!(hl[0].style, Style::CodeKw);
    assert_eq!(hl.last().unwrap().style, Style::CodeCmt);
    let hl = highlight_line("def f(): # c", "py");
    assert_eq!(hl.last().unwrap().style, Style::CodeCmt);
}

#[test]
fn validation_codes() {
    let m = meta();
    assert!(parse_message_json(&base().to_string(), &m).is_ok());
    let mut bad = base();
    bad["channel"] = json!("nope");
    assert_eq!(
        parse_message_value(&bad, &m).unwrap_err().code,
        UNKNOWN_CHANNEL
    );
    let mut bad = base();
    bad["text"] = json!("bad\u{7}bell");
    assert_eq!(
        parse_message_value(&bad, &m).unwrap_err().code,
        INVALID_MESSAGE
    );
    let mut bad = base();
    bad["extra"] = json!(1);
    assert_eq!(
        parse_message_value(&bad, &m).unwrap_err().code,
        INVALID_MESSAGE
    );
    let mut bad = base();
    bad["reply_to"] = json!("m000001");
    assert_eq!(
        parse_message_value(&bad, &m).unwrap_err().code,
        INVALID_MESSAGE
    );
    let bad = json!({"id":"m2","channel":"general","ts":1,"author":"u_aria","kind":"embed"});
    assert_eq!(
        parse_message_value(&bad, &m).unwrap_err().code,
        INVALID_MESSAGE
    );
}

#[test]
fn row_count_lean_matches_full_render() {
    let m = meta();
    let cases = vec![
        base(),
        json!({"id":"m000002","channel":"general","ts":1767600060637i64,"author":"u_blake","kind":"code","text":"see <@u_aria>","code":{"lang":"rust","source":"fn main() {\n    println!(\"hi\"); // 一\n}"},"reactions":{"👍":3,"a":1},"flags":{"edited":true,"pinned":true}}),
        json!({"id":"m000003","channel":"dev","ts":1767600120637i64,"author":"u_aria","kind":"embed","text":"","embed":{"title":"Title 一二三","description":"line one\nline two 🚀","fields":[{"name":"a","value":"b c d"},{"name":"empty","value":""}],"footer":"foot"},"attachments":[{"name":"pic.PNG","mime":"image/png","size":1280,"width":640,"height":480},{"name":"file.tar.gz","mime":"application/octet-stream","size":2048}],"reactions":{"🚀":2,"✅":1}}),
        json!({"id":"m000004","channel":"general","ts":1767600180637i64,"author":"u_aria","kind":"attachment","text":"caption **bold**","attachments":[{"name":"doc.pdf","mime":"application/pdf","size":999}],"reply_to":"m000001"}),
    ];
    for c in cases {
        let msg = parse_message_value(&c, &m).unwrap();
        let full = analyse_message(
            &msg,
            &m,
            if msg.reply_to.is_some() {
                Some("↳")
            } else {
                None
            },
        );
        let lean = row_count_lean(&msg, &m);
        assert_eq!(
            lean,
            full.rows.len() as u64,
            "row count mismatch for {}",
            msg.id
        );
    }
}

#[test]
fn lru_evicts_and_peaks() {
    let mut lru: ByteLru<u32, String> = ByteLru::new("t", 100, 3);
    assert!(lru.set(1, "aaaa".into(), 40));
    assert!(lru.set(2, "bbbb".into(), 40));
    assert!(lru.set(3, "cccc".into(), 10));
    assert!(lru.get(&1).is_some()); // 1 is MRU now; 2 is LRU
    assert!(lru.set(4, "dddd".into(), 40)); // must evict 2 (and maybe 3)
    assert!(lru.has(&1));
    assert!(!lru.has(&2));
    assert!(!lru.set(5, "too big".into(), 101));
    let s = lru.stats();
    assert_eq!(s.budget_violations, 0);
    assert_eq!(s.evictions, 1);
    assert_eq!(s.oversize_skips, 1);
    assert!(s.peak_bytes <= 100);
    assert!(s.peak_entries <= 3);
}

fn make_channel(
    meta: &Meta,
    messages: &[Value],
) -> (Vec<u8>, Vec<u8>, ChannelManifest, EagerEngine, Vec<u8>) {
    let mut eager = EagerEngine::new(meta.clone());
    let mut transcript: Vec<u8> = Vec::new();
    let mut offsets = Vec::new();
    let mut lengths = Vec::new();
    let mut row_starts = vec![0u32];
    let mut crcs = Vec::new();
    let mut ids = Vec::new();
    let mut total_rows = 0u32;
    for v in messages {
        let line = serde_json::to_string(v).unwrap();
        let msg = parse_message_json(&line, meta).unwrap();
        let rc = row_count_lean(&msg, meta) as u32;
        offsets.push(transcript.len() as u32);
        lengths.push(line.len() as u32);
        crcs.push(crc32(line.as_bytes()));
        ids.push(encode_id(&msg.id));
        total_rows += rc;
        row_starts.push(total_rows);
        transcript.extend_from_slice(line.as_bytes());
        transcript.push(b'\n');
        eager.append_value(v).unwrap();
    }
    let tcrc = crc32(&transcript);
    let (idx, idx_crc) = build_index(
        &offsets,
        &lengths,
        &row_starts,
        &crcs,
        &ids,
        total_rows,
        transcript.len() as u32,
        tcrc,
    );
    let m = ChannelManifest {
        message_count: messages.len() as u32,
        total_rows,
        payload_bytes: transcript.len() as u32,
        transcript_crc32: tcrc,
        index_bytes: idx.len() as u64,
        index_crc32: idx_crc,
    };
    (transcript, idx, m, eager, ids.concat())
}

fn dev_cm_rows(meta: &Meta, messages: &[Value]) -> u64 {
    messages
        .iter()
        .map(|v| {
            let msg = parse_message_value(v, meta).unwrap();
            row_count_lean(&msg, meta)
        })
        .sum()
}

#[test]
fn index_validate_and_corruption() {
    let m = meta();
    let msgs = vec![
        base(),
        json!({"id":"m000002","channel":"general","ts":1767600060637i64,"author":"u_aria","kind":"plain","text":"second","reply_to":"m000001"}),
        json!({"id":"m000003","channel":"general","ts":1767600120637i64,"author":"u_aria","kind":"plain","text":"third"}),
    ];
    let (_t, idx, cm, _eager, _) = make_channel(&m, &msgs);
    let view = IndexView::validate(&idx, &cm, "general").unwrap();
    assert_eq!(view.n, 3);
    assert_eq!(view.find_id("m000002"), Some(1));
    assert_eq!(view.find_id("m000009"), None);
    let parsed = parse_validated(&idx, &cm, "general").unwrap();
    assert_eq!(parsed.find_id("m000003"), Some(2));
    assert_eq!(parsed.row_start(0), 0);
    let mut bad = idx.clone();
    bad[28 + 4] ^= 0xff;
    assert_eq!(
        IndexView::validate(&bad, &cm, "general").unwrap_err().code,
        CORRUPT_INDEX
    );
    let trunc = idx[..idx.len() - 8].to_vec();
    assert_eq!(
        IndexView::validate(&trunc, &cm, "general")
            .unwrap_err()
            .code,
        CORRUPT_INDEX
    );
}

#[test]
fn manifest_roundtrip_and_errors() {
    let m = meta();
    let msgs = vec![base()];
    let (_t, _i, cm, _e, _) = make_channel(&m, &msgs);
    let mut channels_missing = HashMap::new();
    channels_missing.insert("general".to_string(), cm.clone());
    let manifest_missing = Manifest {
        format: FORMAT.to_string(),
        version: 1,
        wrap_width: 72,
        reply_snippet_cells: 40,
        read_ahead: 4,
        channels: channels_missing,
        total_messages: 1,
        total_rows: 1,
    };
    let s_missing = manifest_missing.to_json_string(&m.channel_ids);
    // dev is missing from manifest -> corrupt manifest
    assert_eq!(
        Manifest::from_json_str(&s_missing, &m).unwrap_err().code,
        CORRUPT_MANIFEST
    );
    let mut channels = HashMap::new();
    channels.insert("general".to_string(), cm.clone());
    channels.insert("dev".to_string(), cm);
    let manifest = Manifest {
        format: FORMAT.to_string(),
        version: 1,
        wrap_width: 72,
        reply_snippet_cells: 40,
        read_ahead: 4,
        channels,
        total_messages: 1,
        total_rows: 1,
    };
    let s = manifest.to_json_string(&m.channel_ids);
    let p = Manifest::from_json_str(&s, &m).unwrap();
    assert_eq!(p.channels["general"].message_count, 1);
    assert_eq!(
        Manifest::from_json_str("{ not json", &m).unwrap_err().code,
        CORRUPT_MANIFEST
    );
}

#[test]
fn lazy_matches_eager_and_handles_corruption() {
    let m = meta();
    let msgs = vec![
        base(),
        json!({"id":"m000002","channel":"general","ts":1767600060637i64,"author":"u_blake","kind":"markdown","text":"replying **to** <@u_aria> 🚀","reply_to":"m000001"}),
        json!({"id":"m000003","channel":"general","ts":1767600120637i64,"author":"u_aria","kind":"code","code":{"lang":"js","source":"const a = 1;\nconsole.log(a);"}}),
        json!({"id":"m000004","channel":"general","ts":1767600180637i64,"author":"u_aria","kind":"embed","embed":{"title":"E","fields":[{"name":"k","value":"v"}]},"reactions":{"👍":2}}),
    ];
    let (transcript, idx, cm, mut eager, _) = make_channel(&m, &msgs);
    let fin = eager.finalize().unwrap();
    assert_eq!(fin["totalRows"], cm.total_rows);
    let dev_msgs: Vec<Value> = msgs[..3]
        .iter()
        .map(|v| {
            let mut x = v.clone();
            x["channel"] = json!("dev");
            x
        })
        .collect();
    let (dev_transcript, dev_idx, dev_cm, _dev_eager, _) = make_channel(&m, &dev_msgs);
    let mut channels = HashMap::new();
    channels.insert("general".to_string(), cm.clone());
    channels.insert("dev".to_string(), dev_cm);
    let manifest = Manifest {
        format: FORMAT.to_string(),
        version: 1,
        wrap_width: 72,
        reply_snippet_cells: 40,
        read_ahead: 4,
        channels,
        total_messages: 7,
        total_rows: cm.total_rows as u64 + dev_cm_rows(&m, &dev_msgs),
    };
    let mut src = MemSource::new();
    src.add_channel("general", transcript.clone(), idx.clone());
    src.add_channel("dev", dev_transcript.clone(), dev_idx.clone());
    let mut lazy = LazyEngine::new(m.clone(), manifest.clone(), src, CacheCaps::default());
    let sw = lazy.switch_channel("general").unwrap();
    assert!(sw.cold);
    assert!(!lazy.switch_channel("general").unwrap().cold);
    let total = cm.total_rows as i64;
    for scroll in 0..total {
        let a = eager.render_viewport("general", scroll, 12, 48).unwrap();
        let b = lazy.render_viewport("general", scroll, 12, 48).unwrap();
        assert_eq!(a.text, b.text, "text mismatch at scroll {scroll}");
        assert_eq!(
            a.metrics_json, b.metrics_json,
            "metrics mismatch at scroll {scroll}"
        );
    }
    // switch to dev, render, then back to general
    let sw = lazy.switch_channel("dev").unwrap();
    assert!(sw.cold);
    let r = lazy.render_viewport("dev", 0, 12, 48).unwrap();
    assert_eq!(r.channel_messages, 3);
    let sw = lazy.switch_channel("general").unwrap();
    assert!(sw.cold);
    let stats = lazy.cache_snapshot();
    assert_eq!(stats.budget_violations(), 0);

    // Corrupt a transcript record byte -> lazy CORRUPT_RECORD at that viewport.
    let mut bad_src = MemSource::new();
    let mut bad_t = transcript.clone();
    let off = 5usize;
    bad_t[off] = if bad_t[off] == b'a' { b'b' } else { b'a' };
    bad_src.add_channel("general", bad_t, idx.clone());
    bad_src.add_channel("dev", dev_transcript.clone(), dev_idx.clone());
    let mut lazy_bad = LazyEngine::new(m.clone(), manifest.clone(), bad_src, CacheCaps::default());
    assert_eq!(
        lazy_bad
            .render_viewport("general", 0, 12, 48)
            .unwrap_err()
            .code,
        CORRUPT_RECORD
    );

    // Truncated transcript -> CORRUPT_TRANSCRIPT on switch.
    let mut trunc_src = MemSource::new();
    trunc_src.add_channel(
        "general",
        transcript[..transcript.len() - 2].to_vec(),
        idx.clone(),
    );
    trunc_src.add_channel("dev", dev_transcript.clone(), dev_idx.clone());
    // dev entry in manifest expects same payload size
    let mut lazy_trunc =
        LazyEngine::new(m.clone(), manifest.clone(), trunc_src, CacheCaps::default());
    assert_eq!(
        lazy_trunc.switch_channel("general").unwrap_err().code,
        CORRUPT_TRANSCRIPT
    );
    // Source with missing transcript -> CORRUPT_TRANSCRIPT.
    struct MissingSource;
    impl TranscriptSource for MissingSource {
        fn close(&mut self) {}
        fn open(&mut self, channel: &str) -> CoreResult<usize> {
            Err(CoreError::new(
                CORRUPT_TRANSCRIPT,
                format!("cannot open transcript for {channel}"),
            ))
        }
        fn read_active(&mut self, _o: usize, _l: usize) -> CoreResult<&[u8]> {
            Err(CoreError::new(CORRUPT_RECORD, "none"))
        }
        fn load_index(&mut self, _c: &str) -> CoreResult<Vec<u8>> {
            Err(CoreError::new(CORRUPT_INDEX, "none"))
        }
    }
    let mut lazy_missing =
        LazyEngine::new(m.clone(), manifest, MissingSource, CacheCaps::default());
    assert_eq!(
        lazy_missing.switch_channel("general").unwrap_err().code,
        CORRUPT_TRANSCRIPT
    );
}

#[test]
fn eager_append_is_atomic_on_error() {
    let m = meta();
    let mut e = EagerEngine::new(m);
    e.append_value(&base()).unwrap();
    let before = e.stats_json();
    let mut bad = base();
    bad["id"] = json!("m000002");
    bad["text"] = json!("bad\u{7}");
    assert_eq!(e.append_value(&bad).unwrap_err().code, INVALID_MESSAGE);
    let after = e.stats_json();
    assert_eq!(before["retained"], after["retained"]);
    let mut dup = base();
    dup["text"] = json!("dup");
    assert_eq!(e.append_value(&dup).unwrap_err().code, INVALID_MESSAGE);
    assert_eq!(e.stats_json()["retained"], before["retained"]);
}
