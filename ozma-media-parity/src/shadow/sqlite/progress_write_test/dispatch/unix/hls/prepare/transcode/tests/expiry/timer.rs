// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use periodic::{BATCH, HISTORY, OBSERVER};

// Passive observations only: no request, wakeup, or acknowledgement to the worker.
async fn observe(socket: &mut UnixStream, offset: i64, status: u8) -> [u8; 3] {
    timeout(LIMIT, async {
        loop {
            let mut frame = [0; 12];
            socket.read_exact(&mut frame).await.unwrap();
            if status == b'S' {
                if frame == [b'S'; 12] {
                    return [0; 3];
                }
                continue;
            }
            if i64::from_be_bytes(frame[..8].try_into().unwrap()) != BASE + offset {
                continue;
            }
            // Older observations at the same timestamp may still be queued
            // when a stale lease is restored or the encoder releases its slot.
            if status == b'T' && matches!(frame[8], b'B' | b'F') {
                continue;
            }
            assert_eq!(frame[8], status, "tick at {offset}");
            let counts: [u8; 3] = frame[9..].try_into().unwrap();
            assert!(counts.iter().all(|n| usize::from(*n) <= BATCH));
            return counts;
        }
    })
    .await
    .unwrap()
}

async fn shutdown(w: &mut Generation, socket: &mut UnixStream) {
    w.retire(false).await;
    observe(socket, 0, b'S').await;
    assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
}

async fn login(w: &Generation) -> String {
    let (status, _, doc) = exchange(
        w,
        "POST",
        "/Users/AuthenticateByName",
        "",
        r#"{"Username":"one","Pw":"synthetic-one"}"#,
    )
    .await;
    assert_eq!(status, 200);
    format!("X-Emby-Token: {}\r\n", doc["AccessToken"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_periodic_retention() {
    for media in [false, true] {
        timeout(Duration::from_secs(120), exercise_timer(media))
            .await
            .unwrap();
    }
}

async fn exercise_timer(media: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    super::super::super::super::tests::python(&root, None);
    let cases = oracle(&root, &["expiry"]);
    let case = &cases[0];
    if media {
        tickets::provision(&root);
    }
    let prefix = if media { "/emby" } else { "" };
    let path = format!("{prefix}{}", case["path"].as_str().unwrap());
    let body = case["data"].to_string();
    let listener = UnixListener::bind(root.join(OBSERVER)).unwrap();
    let mut w = start(&root, 1).await;
    let (mut first, _) = listener.accept().await.unwrap();
    let headers = login(&w).await;
    observe(&mut first, 0, b'T').await;
    let marker = root.join("lose-compat-response");
    fs::write(&marker, []).unwrap();
    assert_eq!(exchange(&w, "POST", &path, &headers, &body).await.0, 504);
    w.retire(true).await;
    fs::remove_file(marker).unwrap();
    let db = compat(&root).unwrap();
    let native = database(&root).unwrap();
    let state = || {
        db.query_row(
            "SELECT state,stopped_at FROM compat_sessions WHERE started_at=?",
            [BASE],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .unwrap()
    };
    // No more HTTP until after unattended package, ticket and idle cleanup.
    advance(&root, 14398);
    let mut w = start(&root, 2).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    let before = tokio::time::Instant::now();
    advance(&root, 14399);
    for _ in 0..2 {
        assert_eq!(observe(&mut socket, 14399, b'T').await, [0; 3]);
    }
    assert!(before.elapsed() >= Duration::from_millis(100));
    occupancy(&root, true, 1);
    // Keep at least one stale epoch throughout the rotation.
    let mut previous = None;
    for (i, (_, _, store)) in STORES.into_iter().enumerate() {
        let epoch = root.join(store).join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(&epoch, "999").unwrap();
        if let Some((file, data)) = previous.replace((epoch, saved)) {
            fs::write(file, data).unwrap();
        }
        advance(&root, 14400 + i as i64);
        observe(&mut socket, 14400 + i as i64, b'F').await;
        occupancy(&root, true, 1);
        trace(&root, b"P");
    }
    let (file, data) = previous.unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    fs::write(file, data).unwrap();
    advance(&root, 14404);
    observe(&mut socket, 14404, b'F').await;
    occupancy(&root, true, 1);
    db.execute_batch("ROLLBACK").unwrap();
    advance(&root, 14405);
    observe(&mut socket, 14405, b'T').await;
    assert_eq!(count(&db, "compat_stream_tickets"), 0);
    for table in ["fixture_transcode_link", "compat_session_hls"] {
        assert_eq!(count(&db, table), 0);
    }
    for table in [
        "fixture_hls_pins",
        "fixture_transcode_owner",
        "fixture_hls_reservation",
    ] {
        assert_eq!(count(&native, table), 0);
    }
    assert_eq!(count(&native, "media_hls_sessions"), 1);
    let dirs = fs::read_dir(root.join("hls"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name())
        .collect::<Vec<_>>();
    assert_eq!(dirs, [SESSION]);
    advance(&root, 43200);
    observe(&mut socket, 43200, b'T').await;
    assert_eq!(state(), ("created".into(), None));
    shutdown(&mut w, &mut socket).await;
    advance(&root, 43201);
    let mut w = start(&root, 3).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert_eq!(observe(&mut socket, 43201, b'T').await, [0, 1, 0]);
    assert_eq!(state(), ("stopped".into(), Some(BASE + 43201)));
    trace(&root, b"P");
    // A new login and active package cross the old session's retention cutoff.
    let cutoff = 43201 + HISTORY;
    advance(&root, cutoff - 10);
    refresh(&native, cutoff - 10);
    native
        .execute(
            "UPDATE media_offer_grants SET valid_until=NULL WHERE offer_id=?",
            [OFFER],
        )
        .unwrap();
    db.execute("UPDATE fixture_login_clock SET at=?", [BASE + cutoff - 10])
        .unwrap();
    let headers = login(&w).await;
    let gate = root.join(STAGED);
    let staged = UnixListener::bind(&gate).unwrap();
    let busy = async {
        let (mut stream, _, _) = super::super::super::super::tests::paused(&staged).await;
        advance(&root, cutoff - 9);
        observe(&mut socket, cutoff - 9, b'B').await;
        stream.write_all(&[1]).await.unwrap();
    };
    let ((status, _, doc), ()) = tokio::join!(exchange(&w, "POST", &path, &headers, &body), busy);
    assert_eq!(status, 200);
    fs::remove_file(gate).unwrap();
    let event =
        json!({"ItemId":case["data"]["MediaSourceId"],"PlaySessionId":doc["PlaySessionId"]});
    assert_eq!(
        exchange(
            &w,
            "POST",
            &format!("{prefix}/Sessions/Playing"),
            &headers,
            &event.to_string()
        )
        .await
        .0,
        204
    );
    // Add one newer stopped row and an unrelated viewer's old history.
    let copy = |id: &str, user: &str, at: i64| {
        assert_eq!(db.execute("INSERT INTO compat_sessions(session_id,user_id,token_hash,item_id,offer_id,grant_id,device_id,device_name,started_at,updated_at,state,stopped_at)
        SELECT ?1,?2,token_hash,item_id,offer_id,grant_id,'','',?3,?3,'stopped',?3 FROM compat_sessions WHERE state='playing'",params![id,user,at]).unwrap(),1)
    };
    copy("newer", USER, BASE + 43204);
    copy("foreign", "other", BASE);
    for (i, at) in [cutoff - 1, cutoff, cutoff + 1].into_iter().enumerate() {
        advance(&root, at);
        let counts = observe(&mut socket, at, b'T').await;
        assert_eq!(counts, [0, 0, u8::from(i == 2)]);
        let viewer: usize = db
            .query_row(
                "SELECT count(*) FROM compat_sessions WHERE user_id=?",
                [USER],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(json!(viewer), case["retention"][i]);
        occupancy(&root, true, viewer + 1);
    }
    // Queue more than one batch while history writes are fenced.
    let epoch = root
        .join("compat")
        .join(ozma_capability::leases::EPOCH_FILE);
    let saved = fs::read(&epoch).unwrap();
    fs::write(&epoch, "999").unwrap();
    advance(&root, cutoff + 2);
    observe(&mut socket, cutoff + 2, b'F').await;
    for i in 0..BATCH + 2 {
        copy(&format!("old-{i}"), USER, BASE);
    }
    observe(&mut socket, cutoff + 2, b'F').await;
    assert_eq!(count(&db, "compat_sessions"), BATCH + 5);
    fs::write(epoch, saved).unwrap();
    assert_eq!(
        observe(&mut socket, cutoff + 2, b'T').await,
        [0, 0, BATCH as u8]
    );
    assert_eq!(observe(&mut socket, cutoff + 2, b'T').await, [0, 0, 2]);
    occupancy(&root, true, 3);
    trace(&root, b"PPA");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM compat_sessions WHERE session_id IN ('newer','foreign')",
            [],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        2
    );
    shutdown(&mut w, &mut socket).await;
    let mut w = start(&root, 4).await;
    let (mut socket, _) = listener.accept().await.unwrap();
    assert_eq!(observe(&mut socket, cutoff + 2, b'T').await, [0; 3]);
    trace(&root, b"PPA");
    stream(
        &w,
        doc["MediaSources"][0]["DirectStreamUrl"].as_str().unwrap(),
    )
    .await;
    let (status, _, list) = exchange(&w, "GET", &format!("{prefix}/Sessions"), &headers, "").await;
    assert_eq!(status, 200);
    assert_eq!(list[0]["PlaySessionId"], doc["PlaySessionId"]);
    shutdown(&mut w, &mut socket).await;
}
