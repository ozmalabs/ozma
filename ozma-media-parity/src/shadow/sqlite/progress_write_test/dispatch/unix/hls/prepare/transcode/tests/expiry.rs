// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
mod timer;
use tokio::net::UnixListener;
const BASE: i64 = 2_051_222_400;
fn advance(root: &Path, offset: i64) {
    let path = root.join("private/connection/clock");
    let tmp = path.with_extension("next");
    fs::write(&tmp, (BASE + offset).to_string()).unwrap();
    fs::rename(tmp, path).unwrap();
}
fn refresh(db: &Connection, offset: i64) {
    let stamp = DateTime::from_timestamp(BASE + offset, 0)
        .unwrap()
        .to_rfc3339();
    assert_eq!(db.execute("UPDATE media_delivery_offers SET observed_at=?1,payload=json_set(payload,'$.observed_at',?1,'$.verified_readiness_evidence.observed_at',?1) WHERE offer_id=?2",params![stamp,OFFER]).unwrap(),1);
}
fn count(db: &Connection, name: &str) -> usize {
    db.query_row(&format!("SELECT count(*) FROM {name}"), [], |r| r.get(0))
        .unwrap()
}
fn occupancy(root: &Path, occupied: bool, sessions: usize) {
    let n = usize::from(occupied);
    let native = database(root).unwrap();
    let db = compat(root).unwrap();
    assert_eq!(count(&native, "media_hls_sessions"), n + 1);
    assert_eq!(count(&native, "fixture_hls_reservation"), 0);
    for table in ["fixture_transcode_owner", "fixture_hls_pins"] {
        assert_eq!(count(&native, table), n);
    }
    for table in ["fixture_transcode_link", "compat_session_hls"] {
        assert_eq!(count(&db, table), n);
    }
    assert_eq!(count(&db, "compat_sessions"), sessions);
    assert_eq!(count(&db, "compat_stream_tickets"), 1);
    assert_eq!(
        fs::read_dir(root.join("hls"))
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.path().is_dir())
            .count(),
        n + 1
    );
}
fn trace(root: &Path, expected: &[u8]) {
    let bytes = fs::read(root.join("compat-posts")).unwrap();
    assert_eq!(bytes.len(), expected.len() * 3);
    assert!(bytes
        .as_chunks::<3>()
        .0
        .iter()
        .map(|s| s[0])
        .eq(expected.iter().copied()));
}
async fn stream(w: &Generation, master: &str) -> String {
    let mut next = master.to_owned();
    for _ in 0..2 {
        let bytes = get(w, &next, 200).await;
        next = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .find(|s| s.starts_with("/Videos/"))
            .unwrap()
            .to_owned();
    }
    Package::decode(&get(w, &next, 200).await).await;
    next
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playback_expiry() {
    for media in [false, true] {
        timeout(Duration::from_secs(120), exercise(media))
            .await
            .unwrap();
    }
}
async fn exercise(media: bool) {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    super::super::super::tests::python(&root, None);
    let cases = oracle(&root, &["expiry"]);
    let case = &cases[0];
    if media {
        tickets::provision(&root);
    }
    let prefix = if media { "/emby" } else { "" };
    let path = format!("{prefix}{}", case["path"].as_str().unwrap());
    let body = case["data"].to_string();
    let native = database(&root).unwrap();
    let db = compat(&root).unwrap();
    let sibling = || {
        ASSETS.map(|name| {
            let path = root.join("hls").join(SESSION).join(name);
            (
                fs::metadata(&path).unwrap().ino(),
                Sha256::digest(fs::read(path).unwrap()),
            )
        })
    };
    let original = sibling();
    let mut w = start(&root, 1).await;
    let (status, _, doc) = exchange(
        &w,
        "POST",
        "/Users/AuthenticateByName",
        "",
        r#"{"Username":"one","Pw":"synthetic-one"}"#,
    )
    .await;
    assert_eq!(status, 200);
    let headers = format!("X-Emby-Token: {}\r\n", doc["AccessToken"].as_str().unwrap());
    let gate = root.join(STAGED);
    let listener = UnixListener::bind(&gate).unwrap();
    let tick = async {
        let (mut stream, _, _) = super::super::super::tests::paused(&listener).await;
        advance(&root, 7);
        stream.write_all(&[1]).await.unwrap();
    };
    let ((status, _, first), ()) = tokio::join!(exchange(&w, "POST", &path, &headers, &body), tick);
    fs::remove_file(gate).unwrap();
    assert_eq!(status, 200);
    let master = first["MediaSources"][0]["DirectStreamUrl"]
        .as_str()
        .unwrap();
    let event = |doc: &Value| {
        json!({"ItemId":case["data"]["MediaSourceId"],"PlaySessionId":doc["PlaySessionId"]})
            .to_string()
    };
    let playing = format!("{prefix}/Sessions/Playing");
    let segment = stream(&w, master).await;
    assert_eq!(
        exchange(&w, "POST", &playing, &headers, &event(&first))
            .await
            .0,
        204
    );
    assert_eq!(
        native
            .query_row(
                "SELECT unixepoch(expires_at) FROM media_hls_sessions WHERE offer_id=?",
                [OFFER],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        BASE + 14400
    );
    assert_eq!(
        db.query_row("SELECT expires_at FROM compat_stream_tickets", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        BASE + 14407
    );
    for (offset, status) in [59, 60, 61, 14399, 14400, 14406, 14407]
        .into_iter()
        .zip(case["statuses"].as_array().unwrap())
    {
        advance(&root, offset);
        match offset {
            60 => {
                assert_eq!(exchange(&w, "POST", &path, &headers, &body).await.0, 404);
                occupancy(&root, true, 1);
            }
            61 => {
                native
                    .execute(
                        "UPDATE media_offer_grants SET valid_until=NULL WHERE offer_id=?",
                        [OFFER],
                    )
                    .unwrap();
            }
            14399 | 14400 => {
                w.retire(false).await;
                w = start(&root, if offset == 14399 { 2 } else { 3 }).await;
                occupancy(&root, offset == 14399, 1);
            }
            _ => {}
        }
        get(
            &w,
            &format!("{prefix}{master}"),
            status.as_u64().unwrap() as u16,
        )
        .await;
        get(&w, &segment, status.as_u64().unwrap() as u16).await;
    }
    refresh(&native, 14407);
    // No client identifier, URL or secret is recovered for this request.
    let marker = root.join("lose-compat-response");
    fs::write(&marker, []).unwrap();
    assert_eq!(exchange(&w, "POST", &path, &headers, &body).await.0, 504);
    w.retire(true).await;
    fs::remove_file(marker).unwrap();
    occupancy(&root, true, 2);
    trace(&root, b"PAPP");
    advance(&root, 28806);
    refresh(&native, 28806);
    w = start(&root, 4).await;
    occupancy(&root, true, 2);
    trace(&root, b"PAPP");
    assert_eq!(exchange(&w, "POST", &path, &headers, &body).await.0, 503);
    occupancy(&root, true, 2);
    advance(&root, 28807);
    if media {
        w.retire(false).await;
        for (_, _, store) in STORES {
            let epoch = root.join(store).join(ozma_capability::leases::EPOCH_FILE);
            let saved = fs::read(&epoch).unwrap();
            fs::write(&epoch, "999").unwrap();
            assert!(Generation::with_profile(&root, 5, ErrorProfile::A4)
                .await
                .is_none());
            fs::write(epoch, saved).unwrap();
            occupancy(&root, true, 2);
        }
        native
            .execute(
                "UPDATE media_hls_sessions SET expires_at=created_at WHERE offer_id=?",
                [OFFER],
            )
            .unwrap();
        assert!(Generation::with_profile(&root, 5, ErrorProfile::A4)
            .await
            .is_none());
        occupancy(&root, true, 2);
        native.execute("UPDATE media_hls_sessions SET expires_at=(SELECT expires_at FROM fixture_transcode_owner) WHERE offer_id=?",[OFFER]).unwrap();
        w = start(&root, 6).await;
        occupancy(&root, false, 2);
    }
    trace(&root, b"PAPPP");
    let (status, _, fresh) = exchange(&w, "POST", &path, &headers, &body).await;
    assert_eq!(status, 200);
    assert!(fresh["PlaySessionId"] != first["PlaySessionId"]);
    occupancy(&root, true, 3);
    let fresh_segment = stream(
        &w,
        fresh["MediaSources"][0]["DirectStreamUrl"]
            .as_str()
            .unwrap(),
    )
    .await;
    get(&w, master, 401).await;
    assert_eq!(
        exchange(
            &w,
            "POST",
            &format!("{playing}/Progress"),
            &headers,
            &event(&first)
        )
        .await
        .0,
        204
    );
    assert_eq!(
        exchange(
            &w,
            "POST",
            &format!("{playing}/Stopped"),
            &headers,
            &event(&fresh)
        )
        .await
        .0,
        204
    );
    occupancy(&root, false, 3);
    get(&w, &fresh_segment, 404).await;
    w.retire(false).await;
    w = start(&root, if media { 7 } else { 5 }).await;
    for (i, offset) in [57607, 57608, 72007, 72008].into_iter().enumerate() {
        advance(&root, offset);
        if i % 2 == 0 {
            refresh(&native, offset);
        }
        let (status, _, list) =
            exchange(&w, "GET", &format!("{prefix}/Sessions"), &headers, "").await;
        assert_eq!(status, 200);
        let mut states = vec![json!(list.as_array().unwrap().len())];
        if states[0] == 1 {
            assert_eq!(list[0]["PlaySessionId"], first["PlaySessionId"]);
        }
        states.extend(
            db.prepare("SELECT state FROM compat_sessions ORDER BY started_at")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|s| json!(s.unwrap())),
        );
        assert_eq!(json!(states), case["states"][i]);
    }
    assert_eq!(sibling(), original);
    trace(&root, b"PAPPPPRS");
    w.retire(false).await;
}
