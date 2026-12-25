// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
mod discovery_test;
mod dual;
pub(in super::super::super) use dual::decode_switch;

const FIRST: &str = r#"{"audio_stream_index":1,"subtitle_stream_index":null}"#;
const SECOND: &str = r#"{"audio_stream_index":2}"#;
const BURN: &str = r#"{"audio_stream_index":2,"subtitle_stream_index":3}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nullable_ready_lookup_matches_python_across_replacement() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let lookup = || serde_json::from_slice::<Value>(&python(&root, Some("lookup"))).unwrap();
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let null = r#"{"audio_stream_index":null}"#;
    let initial = post_to(&first, Some(&write), FIRST, 201).await;
    let id = initial["session_id"].as_str().unwrap();
    assert_eq!(lookup(), json!([null, null, id, null, null]));
    let default = post_to(&first, Some(&write), null, 201).await;
    let latest = default["session_id"].as_str().unwrap();
    assert_ne!(latest, id);
    assert_eq!(default["audio_stream_index"], 1);
    assert_eq!(lookup(), json!([null, null, latest, null, null]));
    assert_eq!(post_to(&first, Some(&write), FIRST, 200).await, default);
    first.retire(false).await;

    let mut next = Generation::start(&root, 2).await;
    assert_eq!(lookup(), json!([null, null, latest, null, null]));
    assert_eq!(post_to(&next, Some(&write), FIRST, 200).await, default);
    let close = format!("{HLS}{id}");
    assert_eq!(request(&next, "DELETE", &close, &write, "").await.0, 204);
    let omitted = enqueue(&next, &write, "{}").await;
    let (status, created) = finish(&next, &omitted, &read).await;
    assert_eq!(status, 200);
    assert_ne!(created["session_id"], latest);
    assert_eq!(created["audio_stream_index"], 1);
    // In-memory dedup is independent of the nullable SQLite lookup.
    assert_eq!(enqueue(&next, &write, null).await, omitted);
    assert_eq!(
        lookup(),
        json!([null, null, created["session_id"], null, null])
    );
    let explicit = enqueue(&next, &write, FIRST).await;
    assert_ne!(explicit, omitted);
    assert_eq!(finish(&next, &explicit, &read).await, (200, created));
    next.retire(false).await;
}

async fn enqueue(worker: &Generation, write: &str, body: &str) -> String {
    let (code, answer) = request(worker, "POST", POST, write, body).await;
    assert_eq!(code, 202);
    answer["status_url"].as_str().unwrap().into()
}

async fn decode(segment: &[u8], args: &[&str]) -> Vec<u8> {
    decode_format(segment, "mpegts", args).await
}

async fn decode_format(segment: &[u8], format: &str, args: &[&str]) -> Vec<u8> {
    let mut child = Command::new("/usr/bin/ffmpeg")
        .env_clear()
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-threads",
            "1",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-i",
            "pipe:0",
        ])
        .args(args)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let ((), result) = tokio::join!(
        async move {
            stdin.write_all(segment).await.unwrap();
            drop(stdin);
        },
        child.wait_with_output()
    );
    let output = result.unwrap();
    assert!(output.status.success());
    output.stdout
}

async fn check(worker: &Generation, read: &str, ready: &Value, index: u32, burn: bool) {
    let id = ready["session_id"].as_str().unwrap();
    assert_eq!(ready["audio_stream_index"], index);
    assert_eq!(
        ready["audio_language"],
        if index == 1 { "eng" } else { "fra" }
    );
    assert_eq!(ready["subtitle_stream_index"], json!(burn.then_some(3)));
    assert_eq!(ready["subtitle_language"], json!(burn.then_some("spa")));
    assert_eq!(ready["subtitle_kind"], json!(burn.then_some("text")));
    assert_eq!(
        *ready,
        serde_json::from_slice::<Value>(&python(&worker.root, Some(id))).unwrap()
    );
    play(worker, read, id, 200).await;
    let path = format!("{HLS}{id}/{}", ASSETS[2]);
    let (status, _, segment) = exchange(&worker.router, &path, Some(read), "").await;
    assert_eq!(status, 200);
    decoded(segment, index, burn, 320 * 240).await;
}

async fn decoded(segment: Vec<u8>, index: u32, burn: bool, pixels: usize) {
    let pcm = decode(
        &segment,
        &["-map", "0:a:0", "-ac", "1", "-ar", "8000", "-f", "s16le"],
    )
    .await;
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    let hz = samples[4000..12000]
        .windows(2)
        .filter(|w| w[0] <= 0 && w[1] > 0)
        .count();
    assert!(
        hz.abs_diff(index as usize * 440) < 5,
        "decoded tone: {hz} Hz"
    );
    // The source is black. Only frames during the embedded cue have bright glyphs.
    let gray = decode(
        &segment,
        &[
            "-map", "0:v:0", "-vf", "fps=5", "-pix_fmt", "gray", "-threads", "1", "-f", "rawvideo",
        ],
    )
    .await;
    assert_eq!(gray.len() % pixels, 0);
    let bright: Vec<_> = gray
        .chunks_exact(pixels)
        .map(|frame| frame.iter().filter(|&&v| v > 128).count())
        .collect();
    assert!(bright.len() >= 9 && bright[0] == 0 && bright.last() == Some(&0));
    if burn {
        assert!(bright[3..7].iter().all(|n| *n > 30), "{bright:?}");
    } else {
        assert!(bright.iter().all(|n| *n == 0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selected_hls_tracks_across_replacement() {
    timeout(Duration::from_secs(90), exercise_tracks())
        .await
        .unwrap();
}

async fn exercise_tracks() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    for bad in [
        r#"{"audio_stream_index":true}"#,
        r#"{"audio_stream_index":-1}"#,
        r#"{"audio_stream_index":1.0}"#,
        r#"{"subtitle_stream_index":"3"}"#,
        r#"{"subtitle_stream_index":100001}"#,
        r#"{"audio":2}"#,
    ] {
        let expected = json!({"detail":"HLS session options are invalid"});
        assert_eq!(post_to(&first, Some(&write), bad, 422).await, expected);
        assert_eq!(
            request(&first, "POST", POST, &write, bad).await,
            (422, expected)
        );
    }
    for (bad, detail) in [
        (
            r#"{"audio_stream_index":3}"#,
            "Selected audio track is unavailable",
        ),
        (
            r#"{"subtitle_stream_index":2}"#,
            "Selected subtitle track is unavailable or unsupported",
        ),
    ] {
        assert_eq!(
            post_to(&first, Some(&write), bad, 422).await,
            json!({"detail":detail})
        );
        let url = enqueue(&first, &write, bad).await;
        assert_eq!(
            finish(&first, &url, &read).await,
            (
                422,
                json!({"job_id":url.strip_prefix(jobs::PREFIX).unwrap(),"status":"failed","detail":detail})
            )
        );
    }
    for bad in [
        r#"{"audio_stream_index":0}"#,
        r#"{"audio_stream_index":100000}"#,
    ] {
        assert_eq!(
            post_to(&first, Some(&write), bad, 422).await["detail"],
            "Selected audio track is unavailable"
        );
    }
    let a = post_to(&first, Some(&write), "{}", 201).await;
    assert_eq!(post_to(&first, Some(&write), FIRST, 200).await, a);
    check(&first, &read, &a, 1, false).await;
    let listener = UnixListener::bind(root.join(RUNNING)).unwrap();
    let url = enqueue(&first, &write, SECOND).await;
    let (mut gate, _, _) = paused(&listener).await;
    assert_eq!(
        enqueue(
            &first,
            &write,
            r#"{"subtitle_stream_index":null,"audio_stream_index":2}"#
        )
        .await,
        url
    );
    assert_eq!(request(&first, "POST", POST, &write, BURN).await.0, 429);
    gate.write_u8(1).await.unwrap();
    fs::remove_file(root.join(RUNNING)).unwrap();
    let (code, b) = finish(&first, &url, &read).await;
    assert_eq!(code, 200);
    assert_ne!(a["session_id"], b["session_id"]);
    assert_eq!(post_to(&first, Some(&write), SECOND, 200).await, b);
    check(&first, &read, &b, 2, false).await;
    let close = format!("{HLS}{}", a["session_id"].as_str().unwrap());
    assert_eq!(request(&first, "DELETE", &close, &write, "").await.0, 204);
    let sub = enqueue(&first, &write, BURN).await;
    assert_ne!(url, sub);
    let (code, c) = finish(&first, &sub, &read).await;
    assert_eq!(code, 200, "{c}");
    assert_ne!(b["session_id"], c["session_id"]);
    assert_eq!(enqueue(&first, &write, BURN).await, sub);
    assert_eq!(enqueue(&first, &write, SECOND).await, url);
    check(&first, &read, &c, 2, true).await;
    first.retire(false).await;
    let mut next = Generation::start(&root, 2).await;
    for (body, expected, burn) in [(SECOND, &b, false), (BURN, &c, true)] {
        assert_eq!(post_to(&next, Some(&write), body, 200).await, *expected);
        let fresh = enqueue(&next, &write, body).await;
        assert_eq!(finish(&next, &fresh, &read).await, (200, expected.clone()));
        check(&next, &read, expected, 2, burn).await;
        play(
            &next,
            &next.auth.issue("fixture-user-2", &[Scope::Read]),
            expected["session_id"].as_str().unwrap(),
            403,
        )
        .await;
    }
    // A metadata edit cannot turn the burned rendition into a different
    // selection, even if its segment hashes are unchanged.
    let id = c["session_id"].as_str().unwrap();
    let change = |index: u32, language: &str| {
        assert_eq!(db.execute("UPDATE media_hls_sessions SET audio_stream_index=?,audio_language=? WHERE session_id=?",params![index,language,id]).unwrap(),1)
    };
    change(1, "eng");
    play(&next, &read, id, 404).await;
    change(2, "fra");
    let close = format!("{HLS}{}", b["session_id"].as_str().unwrap());
    assert_eq!(request(&next, "DELETE", &close, &write, "").await.0, 204);
    let first_burn = r#"{"audio_stream_index":1,"subtitle_stream_index":3}"#;
    let d = post_to(&next, Some(&write), first_burn, 201).await;
    assert_ne!(d["session_id"], c["session_id"]);
    check(&next, &read, &d, 1, true).await;
    assert_eq!(post_to(&next, Some(&write), BURN, 200).await, c);
    next.retire(false).await;
}
