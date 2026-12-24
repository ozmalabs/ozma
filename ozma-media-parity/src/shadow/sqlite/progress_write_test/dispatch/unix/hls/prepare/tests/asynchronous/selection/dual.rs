// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::crash::{kill_at, rows};
use super::*;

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

async fn verify(worker: &Generation, read: &str, ready: &Value, reference: &Value, burn: bool) {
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
    for (name, width, height) in [(HIGH[1], 640, 360), (ASSETS[2], 426, 240)] {
        let bytes = get_asset(worker, read, id, name, 200).await;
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
                "stream=codec_name,width,height,channels,sample_rate",
                "-of",
                "json",
                "pipe:0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        probe.stdin.take().unwrap().write_all(&bytes).await.unwrap();
        let output = probe.wait_with_output().await.unwrap();
        assert!(output.status.success());
        let streams = serde_json::from_slice::<Value>(&output.stdout).unwrap();
        assert_eq!(
            streams["streams"],
            json!([{"codec_name":"h264","width":width,"height":height},{"codec_name":"aac","sample_rate":"48000","channels":2}])
        );
        decoded(bytes, if burn { 2 } else { 1 }, burn, width * height).await;
    }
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
    assert!(stage.join(ASSETS[2]).metadata().unwrap().len() > 188);
    assert_eq!(stage.join(HIGH[1]).metadata().unwrap().len(), 0);
    let worker = launch(2).await;
    assert_eq!(rows(&db, &partial), (0, 0, 0));
    assert!(!stage.exists());
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    let lost = kill_at(worker, &db, &write, publication::RENAMED).await;
    let orphan = hls.join(&lost);
    let saved = fs::read(orphan.join(HIGH[1])).unwrap();
    fs::write(orphan.join(HIGH[1]), b"foreign").unwrap();
    assert!(Generation::activate(&root, 3).await.is_none());
    assert!(orphan.join(ASSETS[2]).is_file());
    assert_eq!(rows(&db, &lost), (1, 0, 0));
    fs::write(orphan.join(HIGH[1]), saved).unwrap();
    let second = launch(4).await;
    assert!(!orphan.exists());
    let plain = kill_at(second, &db, &write, publication::COMMITTED).await;
    let mut third = launch(5).await;
    assert_eq!(fs::read(&attempts).unwrap(), b"PPP");
    assert_eq!(rows(&db, &plain), (0, 1, 1));
    let a = post_to(&third, Some(&write), FIRST, 200).await;
    assert_eq!(a["session_id"], plain);
    verify(&third, &read, &a, &reference, false).await;
    let url = enqueue(&third, &write, BURN).await;
    let (status, b) = finish(&third, &url, &read).await;
    assert_eq!(status, 200, "{b}");
    assert_eq!(enqueue(&third, &write, BURN).await, url);
    let id = b["session_id"].as_str().unwrap();
    assert_ne!(plain, id);
    verify(&third, &read, &b, &reference, true).await;
    for name in HIGH {
        get_asset(&third, &other, id, name, 403).await;
    }
    for name in [
        "720p/index.m3u8",
        "360p/segment_00001.ts",
        "360p/caption-source.mp4",
    ] {
        get_asset(&third, &read, id, name, 404).await;
    }
    get_asset(&third, &read, SESSION, HIGH[1], 404).await;
    third.retire(false).await;
    let mut next = launch(6).await;
    assert_eq!(post_to(&next, Some(&write), BURN, 200).await, b);
    verify(&next, &read, &b, &reference, true).await;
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
    for (bad, good) in [(HIGH[1], ASSETS[2]), (ASSETS[2], HIGH[1])] {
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
    verify(&next, &read, &a, &reference, false).await;
    next.retire(false).await;
}
