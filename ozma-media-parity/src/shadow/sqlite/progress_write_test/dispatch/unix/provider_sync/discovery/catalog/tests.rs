// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::super::super::{
    capture_fixture, exchange,
    playback::bindings::{call, open, read},
    tickets, workspace, Generation, Scope, OPEN,
};
use super::*;
use tokio::net::UnixListener;

fn oracle(root: &Path) -> Value {
    let script=concat!(env!("CARGO_MANIFEST_DIR"),
        "/src/shadow/sqlite/progress_write_test/dispatch/unix/provider_sync/discovery/catalog/oracle.py");
    let output = std::process::Command::new("python3")
        .args(["-IB", script])
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_catalog_matches_python_over_tcp() {
    for media_variant in [false, true] {
        let (scratch, _trace) = workspace(&capture_fixture());
        let root = scratch.0.canonicalize().unwrap();
        if media_variant {
            tickets::provision(&root);
        }
        let private = media(&root).await;
        let movie = fs::read(private.join("media/movie.mp4")).unwrap();
        let mut requests = script(&["ab"], 1);
        for _ in 0..2 {
            requests.extend([
                (0, 'a', source_peer::Case::Ready),
                (2, 'a', source_peer::Case::Ready),
            ]);
        }
        let peer = source_peer::Peer::launch(private, Viewer::Alice, requests, true).await;
        let db = seed(&root, peer.addr);
        fs::write(root.join(PLAYBACK), []).unwrap();
        fs::write(root.join("playback-clock"), "201").unwrap();
        let listener = UnixListener::bind(root.join(CLOCK)).unwrap();
        let launch = async |generation| {
            let worker = Generation::start(&root, generation).await;
            let (mut clock, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
            clock.write_u16(peer.addr.port()).await.unwrap();
            assert_eq!(
                timeout(LIMIT, clock.read_u8()).await.unwrap().unwrap(),
                b'A'
            );
            (worker, clock)
        };
        let (mut worker, mut clock) = launch(1).await;
        tick(&mut clock, b'F', b'K').await;
        db.execute("INSERT INTO provider_media_items(provider,principal_scope,provider_item_id,title,title_key,media_type,provider_ids,raw_reference,source_revision,observed_at,freshness)
            VALUES('jellyfin','viewer:fixture-user-2',?,'Synthetic private-sentinel','synthetic private-sentinel','movie','{}','{}','private-sentinel',?,'fresh')",params!["f".repeat(32),NOW]).unwrap();
        let corpus = oracle(&root);
        let jwt = worker.auth.issue("fixture-user-1", &[Scope::Read]);
        let write = worker.auth.issue("fixture-user-1", &[Scope::Write]);
        let foreign = worker.auth.issue("fixture-user-2", &[Scope::Read]);
        let revoked = worker
            .auth
            .issue("fixture-user-1", &[Scope::Read, Scope::Write]);
        worker.auth.revoke_token(&revoked).unwrap();
        let mut content = String::new();
        let mut offer = String::new();
        let mut session = String::new();
        const USER: &str = "fixture-user-1";
        let mut cursor = String::new();
        let play = async |w: &Generation, url: &str, status| {
            let (code, _, body) = exchange(&w.router, url, Some(&jwt), "").await;
            assert_eq!(code, status);
            if code == 200 {
                assert_eq!(body, movie);
            }
        };
        for (i, case) in corpus["cases"].as_array().unwrap().iter().enumerate() {
            let mut path = case[0].as_str().unwrap().to_owned();
            if i == corpus["restart"].as_u64().unwrap() as usize {
                let lease =
                    call(&worker, USER, OPEN, &open(&offer, "catalog-selection"), 200).await;
                session = read(&lease);
                play(&worker, &content, 200).await;
                worker.retire(false).await;
                (worker, clock) = launch(2).await;
                assert_eq!(
                    call(&worker, USER, &session, &Value::Null, 200).await["offer_id"],
                    offer
                );
                assert!(path.ends_with(&cursor) && !cursor.is_empty());
                path = format!("/api/v1/media/catalog/search?q=Syn&limit=2&cursor={cursor}");
                play(&worker, &content, 200).await;
            }
            if i == corpus["revoke"].as_u64().unwrap() as usize {
                assert_eq!(db.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND offer_id LIKE 'jellyfin:%'",[ALICE_SCOPE]).unwrap(),2);
                play(&worker, &content, 404).await;
                call(&worker, USER, &session, &Value::Null, 404).await;
                call(&worker, USER, OPEN, &open(&offer, "catalog-selection"), 404).await;
            }
            if i == corpus["stale"].as_u64().unwrap() as usize {
                let tx = db.unchecked_transaction().unwrap();
                assert_eq!(tx.execute("UPDATE provider_media_items SET freshness='stale' WHERE principal_scope=? AND provider_item_id=?",params![ALICE_SCOPE,"a".repeat(32)]).unwrap(),1);
                assert_eq!(tx.execute("UPDATE media_scope_revisions SET revision=revision+1 WHERE principal_scope=?",[ALICE_SCOPE]).unwrap(),1);
                tx.commit().unwrap();
            }
            if i == corpus["malformed"].as_u64().unwrap() as usize {
                assert_eq!(db.execute("UPDATE media_delivery_offers SET payload='{}' WHERE principal_scope=? AND work_id='movie:tmdb:101' AND offer_id LIKE 'jellyfin:%'",[ALICE_SCOPE]).unwrap(),1);
            }
            let token = if case[1] == "fixture-user-2" {
                assert_eq!(exchange(&worker.router, &path, None, "").await.0, 401);
                assert_eq!(
                    exchange(&worker.router, &path, Some(&revoked), "").await.0,
                    401
                );
                assert_eq!(
                    exchange(&worker.router, &path, Some(&write), "").await.0,
                    403
                );
                &foreign
            } else {
                &jwt
            };
            let (code, headers, bytes) = exchange(&worker.router, &path, Some(token), "").await;
            assert_eq!(
                code,
                case[2].as_u64().unwrap() as u16,
                "{path}: {}",
                String::from_utf8_lossy(&bytes)
            );
            assert!(!headers.contains("set-cookie"));
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body, case[3], "{path}");
            for marker in [
                "viewer:fixture-user-2",
                "private-sentinel",
                "grant_id",
                "synthetic-A.alpha_1",
                root.to_str().unwrap(),
            ] {
                assert!(!body.to_string().contains(marker));
            }
            if let Some(url) = body["content_url"].as_str() {
                content = url.to_owned();
                offer = body["offer"]["offer_id"].as_str().unwrap().to_owned();
            }
            if let Some(next) = body["next_cursor"].as_str() {
                cursor = next.to_owned();
            }
        }
        let item = format!("/api/v1/media/catalog/items/jellyfin/{}", "b".repeat(32));
        let search = "/api/v1/media/catalog/search?q=synthetic";
        let epoch = root.join("hls").join(ozma_capability::leases::EPOCH_FILE);
        let saved = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        for path in [
            item.as_str(),
            search,
            "/api/v1/media/offers/select?work_id=x",
        ] {
            assert_eq!(exchange(&worker.router, path, Some(&jwt), "").await.0, 503);
        }
        fs::write(epoch, saved).unwrap();
        assert_eq!(db.execute("UPDATE provider_media_items SET raw_reference=json_set(raw_reference,'$.Path','private-sentinel') WHERE principal_scope=? AND provider_item_id=?",params![ALICE_SCOPE,"b".repeat(32)]).unwrap(),1);
        for path in [item.as_str(), search] {
            let (code, _, body) = exchange(&worker.router, path, Some(&jwt), "").await;
            assert_eq!(code, 503);
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"detail":"Media catalog is unavailable"})
            );
        }
        drop(clock);
        worker.retire(false).await;
        peer.check(1);
    }
}
