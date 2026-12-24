// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use discovery::{PATH_TRACKS, PROBED};

async fn tracks(worker: &Generation, token: Option<&str>, path: &str, code: u16) -> Value {
    let (status, headers, body) = exchange(&worker.router, path, token, "").await;
    contained(&body, token);
    assert!(!headers.contains("set-cookie"));
    assert_eq!(status, code, "{}", String::from_utf8_lossy(&body));
    if code == 401 || code == 403 {
        return Value::Null;
    }
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offer_tracks_over_unix() {
    for capability_name in ["probe", "media"] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        python(&root, None);
        let oracle: Value = serde_json::from_slice(&python(&root, Some("tracks"))).unwrap();
        if capability_name == "media" {
            tickets::provision(&root);
        }
        assert_eq!(capability(&root), capability_name);
        let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        let mut first = Generation::start(&root, 1).await;
        let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
        let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
        let foreign = first.auth.issue("fixture-user-2", &[Scope::Read]);
        tracks(&first, None, PATH_TRACKS, 401).await;
        for token in [&write, &foreign] {
            tracks(&first, Some(token), PATH_TRACKS, 403).await;
        }
        let fetch = async |code| tracks(&first, Some(&read), PATH_TRACKS, code).await;
        let choices = fetch(200).await;
        assert_eq!(choices, oracle);
        assert_eq!(
            tracks(&first, Some(&read), &PATH_TRACKS.replace("%3A", ":"), 200).await,
            choices
        );
        let missing = json!({"detail":"Ready media offer is unavailable"});
        let unavailable = json!({"detail":"Verified media tracks are unavailable"});
        assert_eq!(
            tracks(
                &first,
                Some(&read),
                &PATH_TRACKS.replace("fx-zero", "missing"),
                404
            )
            .await,
            missing
        );
        let path = root.join(SOURCE);
        let saved = root.join("private/saved.mp4");
        fs::rename(&path, &saved).unwrap();
        assert_eq!(fetch(404).await, unavailable);
        std::os::unix::fs::symlink(&saved, &path).unwrap();
        assert_eq!(fetch(404).await, unavailable);
        fs::remove_file(&path).unwrap();
        fs::copy(&saved, &path).unwrap();
        fs::write(&path, b"not the verified media").unwrap();
        assert_eq!(fetch(404).await, unavailable);
        let original: String = db
            .query_row(
                "SELECT payload FROM media_delivery_offers WHERE principal_scope=? AND offer_id=?",
                params![SCOPE, OFFER],
                |r| r.get(0),
            )
            .unwrap();
        let update = |payload: &str| {
            assert_eq!(db.execute("UPDATE media_delivery_offers SET payload=? WHERE principal_scope=? AND offer_id=?",params![payload,SCOPE,OFFER]).unwrap(),1)
        };
        // The invalid MP4 now passes both evidence checks and reaches FFprobe.
        let mut changed: Value = serde_json::from_str(&original).unwrap();
        changed["verified_readiness_evidence"]["content_sha256"] =
            json!(format!("{:x}", Sha256::digest(fs::read(&path).unwrap())));
        update(&changed.to_string());
        assert_eq!(fetch(404).await, unavailable);
        fs::rename(&saved, &path).unwrap();
        let mut changed: Value = serde_json::from_str(&original).unwrap();
        changed["verified_readiness_evidence"]["destination_path_sha256"] = json!("f".repeat(64));
        update(&changed.to_string());
        assert_eq!(fetch(404).await, unavailable);
        update(&original);
        let listener = UnixListener::bind(root.join(PROBED)).unwrap();
        let replace = async {
            let (mut gate, _, _) = paused(&listener).await;
            assert_eq!(
                fetch(503).await,
                json!({"detail":"Media track discovery is unavailable"})
            );
            fs::rename(&path, &saved).unwrap();
            fs::copy(&saved, &path).unwrap();
            gate.write_u8(1).await.unwrap();
        };
        assert_eq!(tokio::join!(fetch(404), replace).0, unavailable);
        fs::rename(&saved, &path).unwrap();
        let revoke = |at: Option<&str>| {
            assert_eq!(db.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope=? AND offer_id=?",params![at,SCOPE,OFFER]).unwrap(),1)
        };
        let drift = async {
            let (mut gate, _, _) = paused(&listener).await;
            revoke(Some("2020-01-01T00:00:00+00:00"));
            gate.write_u8(1).await.unwrap();
        };
        assert_eq!(tokio::join!(fetch(404), drift).0, missing);
        assert_eq!(fetch(404).await, missing);
        revoke(None);
        fs::remove_file(root.join(PROBED)).unwrap();
        let epoch = root.join("hls").join(ozma_capability::leases::EPOCH_FILE);
        fs::write(&epoch, "99").unwrap();
        assert_eq!(
            fetch(503).await,
            json!({"detail":"Media track discovery is unavailable"})
        );
        fs::write(epoch, "1").unwrap();
        assert_eq!(fetch(200).await, choices);
        for table in ["fixture_hls_reservation", "fixture_hls_pins"] {
            assert_eq!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                0
            );
        }
        let audio = &choices["audio_tracks"];
        let sub = &choices["subtitle_tracks"][0];
        assert_eq!(audio[0]["default"], true);
        assert_eq!(sub["hls_burn_in_supported"], true);
        let plain = json!({"audio_stream_index":audio[0]["stream_index"]}).to_string();
        let burn=json!({"audio_stream_index":audio[1]["stream_index"],"subtitle_stream_index":sub["stream_index"]}).to_string();
        let ready = post_to(&first, Some(&write), &plain, 201).await;
        check(&first, &read, &ready, 1, false).await;
        first.retire(false).await;
        let mut next = Generation::start(&root, 2).await;
        assert_eq!(tracks(&next, Some(&read), PATH_TRACKS, 200).await, choices);
        assert_eq!(post_to(&next, Some(&write), &plain, 200).await, ready);
        let url = enqueue(&next, &write, &burn).await;
        let (status, captioned) = finish(&next, &url, &read).await;
        assert_eq!(status, 200);
        check(&next, &read, &captioned, 2, true).await;
        next.retire(false).await;
    }
}
