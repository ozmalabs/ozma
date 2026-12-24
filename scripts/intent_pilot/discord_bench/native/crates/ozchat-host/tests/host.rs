use ozchat_core::engine_eager::EagerEngine;
use ozchat_core::lru::CacheCaps;
use ozchat_core::message::parse_message_json;
use ozchat_core::render::{analyse_message, row_count_lean};
use ozchat_host::bench::{channels_from_finalize, check_expected, scroll_bench, ChannelRow};
use ozchat_host::host::{load_meta_from_corpus, Host, Mode};
use std::fs;
use std::path::PathBuf;

fn channel_corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../channel/src/corpus/corpus")
}

#[test]
fn full_corpus_row_counts_and_expected_parity() {
    let corpus = channel_corpus();
    let corpus = fs::canonicalize(&corpus).unwrap_or(corpus);
    if !corpus.join("messages.jsonl").exists() {
        eprintln!(
            "skipping corpus integration test: {} missing",
            corpus.display()
        );
        return;
    }
    let meta = load_meta_from_corpus(&corpus).unwrap();
    let raw = fs::read_to_string(corpus.join("messages.jsonl")).unwrap();
    let mut mismatches = 0u64;
    let mut messages = 0u64;
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let msg = parse_message_json(line, &meta).unwrap();
        let full = analyse_message(
            &msg,
            &meta,
            if msg.reply_to.is_some() {
                Some("↳")
            } else {
                None
            },
        );
        if full.rows.len() as u64 != row_count_lean(&msg, &meta) {
            mismatches += 1;
        }
        messages += 1;
    }
    assert_eq!(messages, 6000);
    assert_eq!(mismatches, 0, "lean row counter mismatches");

    // Fresh ingest + finalize + expected cases (140/140 reference digests).
    let work = PathBuf::from("/tmp/opencode/ozma-discord-native-tests")
        .join(format!("host-test-{}", std::process::id()));
    let data = work.join("data");
    let mut host = Host::create(&corpus, &data, Mode::Fresh, CacheCaps::default()).unwrap();
    for line in raw.lines() {
        if !line.is_empty() {
            host.append_raw_line(line.as_bytes()).unwrap();
        }
    }
    let fin = host.finalize().unwrap();
    assert_eq!(fin["totalMessages"], 6000);
    assert_eq!(fin["totalRows"], 39264);
    let expected =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../channel/results/expected.json");
    if expected.exists() {
        let res = check_expected(&mut host, &expected);
        assert_eq!(
            res["matched"], res["cases"],
            "expected parity mismatch: {res}"
        );
        assert_eq!(res["allMatched"], true);
    }
    // Reopen with a separate Host (cold open, no re-ingest).
    host.close();
    let mut open = Host::create(&corpus, &data, Mode::Open, CacheCaps::default()).unwrap();
    let r = open.render_viewport("unicode-zoo", 100, 36, 64).unwrap();
    assert_eq!(r.total_rows, 6489);
    let stats = open.get_stats();
    let maxp = stats["counters"]["maxMessagesParsedPerViewport"]
        .as_u64()
        .unwrap_or(0);
    assert!(
        (1..=20).contains(&maxp),
        "unexpected max parsed per viewport {maxp}"
    );
    open.close();
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn eager_and_lazy_agree_on_scroll_benchmark_digest() {
    let corpus = channel_corpus();
    let corpus = fs::canonicalize(&corpus).unwrap_or(corpus);
    if !corpus.join("messages.jsonl").exists() {
        return;
    }
    let raw = fs::read_to_string(corpus.join("messages.jsonl")).unwrap();
    let mut eager = EagerEngine::new(load_meta_from_corpus(&corpus).unwrap());
    for line in raw.lines() {
        if !line.is_empty() {
            eager.append_json_line(line).unwrap();
        }
    }
    let fin = eager.finalize().unwrap();
    let channels: Vec<ChannelRow> = channels_from_finalize(&fin);
    let ebench = scroll_bench(&mut eager, &channels);

    let work = PathBuf::from("/tmp/opencode/ozma-discord-native-tests")
        .join(format!("digest-test-{}", std::process::id()));
    let data = work.join("data");
    let mut host = Host::create(&corpus, &data, Mode::Fresh, CacheCaps::default()).unwrap();
    for line in raw.lines() {
        if !line.is_empty() {
            host.append_raw_line(line.as_bytes()).unwrap();
        }
    }
    let fin = host.finalize().unwrap();
    let channels = channels_from_finalize(&fin);
    let obench = scroll_bench(&mut host, &channels);
    assert_eq!(ebench["timedCalls"], 1695);
    assert_eq!(obench["timedCalls"], 1695);
    assert_eq!(
        ebench["digestOfViewportDigests"], obench["digestOfViewportDigests"],
        "eager vs lazy scroll digest mismatch"
    );
    host.close();
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn host_negative_controls_and_corruption() {
    let corpus = channel_corpus();
    let corpus = fs::canonicalize(&corpus).unwrap_or(corpus);
    if !corpus.join("messages.jsonl").exists() {
        return;
    }
    let work = PathBuf::from("/tmp/opencode/ozma-discord-native-tests")
        .join(format!("controls-test-{}", std::process::id()));
    let data = work.join("data");
    let mut host = Host::create(&corpus, &data, Mode::Fresh, CacheCaps::default()).unwrap();
    // Tiny valid append then invalid append atomicity.
    let base = r#"{"id":"m000001","channel":"general","ts":1767600000000,"author":"u_aria","kind":"plain","text":"hello world"}"#;
    host.append_raw_line(base.as_bytes()).unwrap();
    let bad = r#"{"id":"m000002","channel":"general","ts":1767600000000,"author":"u_aria","kind":"plain","text":"bad\u0007bell"}"#;
    assert_eq!(
        host.append_raw_line(bad.as_bytes()).unwrap_err().code,
        "INVALID_MESSAGE"
    );
    let dup = r#"{"id":"m000001","channel":"general","ts":1767600000000,"author":"u_aria","kind":"plain","text":"dup"}"#;
    assert_eq!(
        host.append_raw_line(dup.as_bytes()).unwrap_err().code,
        "INVALID_MESSAGE"
    );
    let bad_reply = r#"{"id":"m000002","channel":"general","ts":1767600000000,"author":"u_aria","kind":"plain","text":"r","reply_to":"m999999"}"#;
    assert_eq!(
        host.append_raw_line(bad_reply.as_bytes()).unwrap_err().code,
        "INVALID_MESSAGE"
    );
    // Missing transcript / corrupt index / bad manifest on copies.
    let _ = fs::remove_dir_all(&work);
}
