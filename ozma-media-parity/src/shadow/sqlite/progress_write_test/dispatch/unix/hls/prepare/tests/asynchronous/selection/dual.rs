// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::crash::{kill_at, rows};
use super::*;
use ladder::{HIGH_TS, LOW_TS};

async fn get_asset(
    worker: &Generation,
    read: &str,
    id: &str,
    name: &str,
    expected: u16,
) -> Vec<u8> {
    let (code, headers, bytes) =
        exchange(&worker.router, &format!("{HLS}{id}/{name}"), Some(read), "").await;
    assert_eq!(code, expected, "{name}");
    if code == 200 {
        assert!(headers.contains(if name.ends_with(".ts") {
            "video/mp2t"
        } else {
            "application/vnd.apple.mpegurl"
        }));
        assert_eq!(
            bytes,
            fs::read(worker.root.join("hls").join(id).join(name)).unwrap()
        );
    }
    bytes
}

async fn verify(worker: &Generation, read: &str, ready: &Value, reference: &Value) {
    let id = ready["session_id"].as_str().unwrap();
    assert_eq!(
        *ready,
        serde_json::from_slice::<Value>(&python(&worker.root, Some(id))).unwrap()
    );
    assert_eq!(ready["variants"].as_array().unwrap().len(), 2);
    assert_eq!(ready["variants"][0]["name"], "360p");
    assert_eq!(ready["variants"][1]["name"], "240p");
    for name in [ASSETS[0], HIGH[0], ASSETS[1]] {
        assert_eq!(
            String::from_utf8(get_asset(worker, read, id, name, 200).await).unwrap(),
            reference[name].as_str().unwrap()
        );
    }
    for v in ready["variants"].as_array().unwrap() {
        assert_eq!(v["segment_count"], 3);
    }
}

async fn probe_segment(bytes: &[u8], width: usize, height: usize) -> (Vec<i64>, Vec<i64>) {
    let mut probe = Command::new("/usr/bin/ffprobe")
            .env_clear()
            .kill_on_drop(true)
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "mpegts",
                "-show_entries",
                "stream=codec_name,width,height,channels,sample_rate,time_base:packet=stream_index,pts,flags",
                "-of",
                "json",
                "pipe:0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
    let mut stdin = probe.stdin.take().unwrap();
    let ((), output) = tokio::join!(
        async move {
            stdin.write_all(bytes).await.unwrap();
            drop(stdin);
        },
        probe.wait_with_output()
    );
    let output = output.unwrap();
    assert!(output.status.success());
    let streams = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert_eq!(
        streams["streams"],
        json!([{"codec_name":"h264","width":width,"height":height,"time_base":"1/90000"},{"codec_name":"aac","sample_rate":"48000","channels":2,"time_base":"1/90000"}])
    );
    let mut video = Vec::new();
    let mut audio = Vec::new();
    for p in streams["packets"].as_array().unwrap() {
        let pts = p["pts"].as_i64().unwrap();
        if p["stream_index"] == 0 {
            if video.is_empty() {
                assert!(p["flags"].as_str().unwrap().contains('K'));
            }
            video.push(pts);
        } else {
            audio.push(pts);
        }
    }
    video.sort_unstable();
    (video, audio)
}

async fn switch(
    worker: &Generation,
    read: &str,
    id: &str,
    cues: Option<&Value>,
    high_first: bool,
    mut before_retirement: Option<Vec<u8>>,
) -> (Vec<i64>, Vec<i64>) {
    let mut segments = Vec::new();
    for i in 0..3 {
        let name = if high_first == (i % 2 == 0) {
            HIGH_TS[i]
        } else {
            LOW_TS[i]
        };
        segments.push(match before_retirement.take() {
            Some(bytes) => bytes,
            None => get_asset(worker, read, id, name, 200).await,
        });
    }
    decode_switch(segments, cues, high_first).await
}

pub(in super::super::super::super) async fn decode_switch(
    segments: Vec<Vec<u8>>,
    cues: Option<&Value>,
    high_first: bool,
) -> (Vec<i64>, Vec<i64>) {
    assert_eq!(segments.len(), 3);
    let burn = cues.is_some();
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let mut h264 = Vec::new();
    let mut aac = Vec::new();
    for (i, bytes) in segments.into_iter().enumerate() {
        let (name, width, height) = if high_first == (i % 2 == 0) {
            (HIGH_TS[i], 640, 360)
        } else {
            (LOW_TS[i], 426, 240)
        };
        let (v, a) = probe_segment(&bytes, width, height).await;
        let frames = if i == 2 { 60 } else { 120 };
        assert_eq!(v.len(), frames);
        assert!(v[0].abs_diff(a[0]) < 9000);
        video.extend(v);
        audio.extend(a);
        // Decode each independently; crop only the lower third for cue checks.
        let gray = decode(
            &bytes,
            &[
                "-map",
                "0:v:0",
                "-vf",
                "crop=iw:ih/3:0:ih-oh",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "gray",
                "-threads",
                "1",
                "-f",
                "rawvideo",
            ],
        )
        .await;
        let pixels = width * height / 3;
        assert_eq!(gray.len(), frames * pixels);
        for (j, frame) in gray.chunks_exact(pixels).enumerate() {
            let n = i * 120 + j;
            let visible = frame.iter().filter(|&&b| b > 128).count() > 30;
            let expected = cues.is_some_and(|v| {
                v[if height == 360 { "360p" } else { "240p" }][n]
                    .as_bool()
                    .unwrap()
            });
            assert_eq!(visible, expected, "{name} frame {n}");
            if ![102, 138, 222, 258].contains(&n) {
                assert_eq!(
                    visible,
                    burn && ((102..138).contains(&n) || (222..258).contains(&n)),
                    "{name} frame {n}"
                );
            }
        }
        // MPEG-TS continuity counters are local to each rendition. Demux
        // separately, then feed each decoder the switched elementary stream.
        h264.extend(decode(&bytes, &["-map", "0:v:0", "-c:v", "copy", "-f", "h264"]).await);
        aac.extend(decode(&bytes, &["-map", "0:a:0", "-c:a", "copy", "-f", "adts"]).await);
    }
    assert!(video.windows(2).all(|w| w[1] - w[0] == 3000));
    assert!(audio.windows(2).all(|w| w[1] - w[0] == 1920));
    // A single decoder must also traverse both resolution changes.
    let switched = decode_format(
        &h264,
        "h264",
        &[
            "-map",
            "0:v:0",
            "-vf",
            "scale=160:90",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "gray",
            "-threads",
            "1",
            "-f",
            "rawvideo",
        ],
    )
    .await;
    assert_eq!(switched.len(), 300 * 160 * 90);
    let pcm = decode_format(
        &aac,
        "aac",
        &["-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "s16le"],
    )
    .await;
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    assert_eq!(samples.len(), audio.len() * 1024);
    assert!(samples.len().abs_diff(480000) < 4096);
    for boundary in [4, 8] {
        let center = boundary * 48000 + ((video[0] - audio[0]) * 48000 / 90000) as usize;
        let window = &samples[center - 12000..center + 12000];
        let cycles = window.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        assert!(
            cycles.abs_diff(if burn { 440 } else { 220 }) < 5,
            "{cycles}"
        );
        assert!(window
            .chunks(480)
            .all(|w| w.iter().any(|s| s.unsigned_abs() > 500)));
    }
    (video, audio)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dual_hls_over_unix() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let reference: Value = serde_json::from_slice(&python(&root, Some("dual"))).unwrap();
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let launch = async |n| {
        Generation::with_profile(&root, n, ErrorProfile::A4)
            .await
            .unwrap()
    };
    let first = launch(1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let other = first.auth.issue("fixture-user-2", &[Scope::Read]);
    let hls = root.join("hls");
    let attempts = root.join("private/hls-attempts");
    fs::write(&attempts, []).unwrap();
    let partial = kill_at(first, &db, &write, BETWEEN).await;
    let stage = hls.join(format!(".{partial}.building"));
    for name in LOW_TS {
        assert!(stage.join(name).metadata().unwrap().len() > 188);
    }
    for name in HIGH_TS {
        assert_eq!(stage.join(name).metadata().unwrap().len(), 0);
    }
    let worker = launch(2).await;
    assert_eq!(rows(&db, &partial), (0, 0, 0));
    assert!(!stage.exists());
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    let lost = kill_at(worker, &db, &write, publication::RENAMED).await;
    let orphan = hls.join(&lost);
    let saved = fs::read(orphan.join(HIGH_TS[2])).unwrap();
    fs::write(orphan.join(HIGH_TS[2]), b"foreign").unwrap();
    assert!(Generation::activate(&root, 3).await.is_none());
    assert!(orphan.join(ASSETS[2]).is_file());
    assert_eq!(rows(&db, &lost), (1, 0, 0));
    fs::write(orphan.join(HIGH_TS[2]), saved).unwrap();
    let second = launch(4).await;
    assert!(!orphan.exists());
    let plain = kill_at(second, &db, &write, publication::COMMITTED).await;
    let mut third = launch(5).await;
    assert_eq!(fs::read(&attempts).unwrap(), b"PPP");
    assert_eq!(rows(&db, &plain), (0, 1, 1));
    let a = post_to(&third, Some(&write), FIRST, 200).await;
    assert_eq!(a["session_id"], plain);
    verify(&third, &read, &a, &reference).await;
    let plain_clock = switch(&third, &read, &plain, None, true, None).await;
    let url = enqueue(&third, &write, BURN).await;
    let (status, b) = finish(&third, &url, &read).await;
    assert_eq!(status, 200, "{b}");
    assert_eq!(enqueue(&third, &write, BURN).await, url);
    let id = b["session_id"].as_str().unwrap();
    assert_ne!(plain, id);
    verify(&third, &read, &b, &reference).await;
    let clock = switch(&third, &read, id, Some(&reference), false, None).await;
    assert_eq!(plain_clock, clock);
    for name in HIGH.into_iter().chain(ladder::LATER) {
        get_asset(&third, &other, id, name, 403).await;
    }
    for name in [
        "720p/index.m3u8",
        "360p/segment_00003.ts",
        "360p/caption-source.mp4",
    ] {
        get_asset(&third, &read, id, name, 404).await;
    }
    get_asset(&third, &read, SESSION, HIGH[1], 404).await;
    let first_segment = get_asset(&third, &read, id, HIGH_TS[0], 200).await;
    third.retire(false).await;
    let mut next = launch(6).await;
    assert_eq!(
        switch(
            &next,
            &read,
            id,
            Some(&reference),
            true,
            Some(first_segment)
        )
        .await,
        clock
    );
    assert_eq!(post_to(&next, Some(&write), BURN, 200).await, b);
    verify(&next, &read, &b, &reference).await;
    let dir = hls.join(id);
    let url = enqueue(&next, &write, BURN).await;
    assert_eq!(finish(&next, &url, &read).await, (200, b.clone()));
    let save = root.join("private/upper");
    fs::rename(dir.join("360p"), &save).unwrap();
    std::os::unix::fs::symlink(&save, dir.join("360p")).unwrap();
    get_asset(&next, &read, id, HIGH[0], 404).await;
    get_asset(&next, &read, id, ASSETS[1], 200).await;
    assert_eq!(request(&next, "GET", &url, &read, "").await.0, 410);
    fs::remove_file(dir.join("360p")).unwrap();
    fs::rename(save, dir.join("360p")).unwrap();
    let original = pins(&root, id).unwrap();
    let mut incomplete = original.clone();
    incomplete.as_object_mut().unwrap().remove(HIGH[1]);
    let update = |v: &Value| {
        assert_eq!(
            db.execute(
                "UPDATE fixture_hls_pins SET pins=? WHERE session_id=?",
                params![v.to_string(), id]
            )
            .unwrap(),
            1
        )
    };
    update(&incomplete);
    get_asset(&next, &read, id, HIGH[1], 404).await;
    post_to(&next, Some(&write), BURN, 503).await;
    update(&original);
    for (bad, good) in [
        (HIGH[1], ASSETS[2]),
        (ASSETS[2], HIGH[1]),
        (HIGH_TS[1], HIGH_TS[0]),
        (LOW_TS[2], HIGH_TS[2]),
    ] {
        let saved = fs::read(dir.join(bad)).unwrap();
        fs::copy(dir.join(good), dir.join(bad)).unwrap();
        get_asset(&next, &read, id, bad, 404).await;
        get_asset(&next, &read, id, good, 200).await;
        post_to(&next, Some(&write), BURN, 503).await;
        fs::write(dir.join(bad), saved).unwrap();
    }
    let close = format!("{HLS}{id}");
    assert_eq!(request(&next, "DELETE", &close, &write, "").await.0, 204);
    assert!(!dir.exists());
    verify(&next, &read, &a, &reference).await;
    assert_eq!(
        switch(&next, &read, &plain, None, false, None).await,
        plain_clock
    );
    next.retire(false).await;
}
