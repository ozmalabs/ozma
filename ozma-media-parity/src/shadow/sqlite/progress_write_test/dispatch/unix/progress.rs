// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Read the same leased index as the progress writer, through the shadow adapter.
mod browse;
mod provider;
use super::*;
use crate::shadow::{ShadowCallAuth, ShadowSnapshot, ShadowViewerBinding};

pub(super) fn dispatch(worker: &Writer, request: HttpRequest, cx: &Cx) -> HttpResponse {
    let descriptor = authenticated(&request);
    let auth = ShadowCallAuth {
        authenticated: true,
        principal_kind: Some(descriptor.principal_kind),
        principal_id: Some(descriptor.principal_id),
        auth_method: Some(descriptor.auth_method),
        scopes: descriptor.scopes,
    };
    // Only the fixed viewer is supplied at launch. Native progress and the
    // Continue Watching catalog/grants are read in the adapter's transactions.
    let snapshot = ShadowSnapshot {
        viewer: ShadowViewerBinding {
            principal_user_id: "fixture-user-1".into(),
            principal_scope: "viewer:fixture-user-1".into(),
        },
        now_ms: 0,
        catalog_items: vec![],
        delivery_offers: vec![],
        offer_grants: vec![],
        progress: vec![],
        playback_sessions: vec![],
    };
    let index = worker.progress.get().unwrap();
    let mut projected = match (request.route.as_str(), request.path.as_str()) {
        (PROGRESS_READ, PATH) => index.project_progress(&snapshot, &auth, &request.query),
        (BROWSE_READ, BROWSE) => index.project_browse(&snapshot, &auth, &request.query),
        (CONTINUE_READ, CONTINUE) => index.project_continue_watching(&snapshot, &auth),
        _ => unreachable!(),
    };
    if request.route == PROGRESS_READ
        && projected.status == 200
        && worker.discovery_port.get().is_none()
        && worker.root.join(provider_sync::discovery::ENABLED).exists()
    {
        if let Some(id) = request
            .query
            .strip_prefix("work_id=movie:tmdb:")
            .and_then(|q| q.split_once("&edition_id=jellyfin:"))
            .and_then(|(_, q)| q.split_once("&provider_item_id="))
            .and_then(|(edition, id)| (edition == id).then_some(id))
        {
            match provider_sync::discovery::evidence(worker, cx, id, &request.query) {
                Ok(value) => projected.body["source_evidence"] = value,
                Err(_) => return HttpResponse::json(503, &json!({"detail":"storage unavailable"})),
            }
        }
    }
    if worker.verified(cx).is_err() {
        return HttpResponse::json(503, &json!({"detail":"storage unavailable"}));
    }
    let mut response = HttpResponse::json(projected.status, &projected.body);
    if let Some(cache) = projected.cache_control {
        response = response.header("cache-control", &cache);
    }
    response
}

pub(super) const A: &str =
    "/api/v1/media/progress?work_id=movie%3Atmdb%3A1001&edition_id=jellyfin%3Afx-a";
const B: &str = "/api/v1/media/progress?work_id=movie%3Atmdb%3A1002&edition_id=jellyfin%3Afx-b";

async fn get(worker: &Generation, path: &str, token: Option<&str>, expected: u16) -> Value {
    let (status, headers, bytes) = exchange(&worker.router, path, token, "").await;
    assert_eq!(status, expected, "{path}");
    hls::contained(headers.as_bytes(), token);
    hls::contained(&bytes, token);
    if expected == 200 {
        let cache = headers
            .lines()
            .find(|h| h.to_ascii_lowercase().starts_with("cache-control:"));
        if path == CONTINUE {
            assert!(cache.is_some_and(|h| h.eq_ignore_ascii_case("cache-control: no-store")));
        } else {
            assert!(cache.is_none());
        }
    }
    serde_json::from_slice(&bytes).unwrap()
}

pub(super) async fn gates(worker: &Generation) {
    let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let writer = worker.auth.issue("fixture-user-1", &[Scope::Write]);
    let foreign = worker.auth.issue("fixture-user-2", &[Scope::Read]);
    let revoked = worker
        .auth
        .issue("fixture-user-1", &[Scope::Read, Scope::Write]);
    get(worker, CONTINUE, Some(&revoked), 200).await;
    worker.auth.revoke_token(&revoked).unwrap();
    for path in [A, CONTINUE, BROWSE] {
        get(worker, path, None, 401).await;
        get(worker, path, Some(&revoked), 401).await;
        get(worker, path, Some(&writer), 403).await;
        let denial = get(worker, path, Some(&foreign), 403).await;
        let message = match path {
            A => "Media progress is not bound to this authenticated user",
            BROWSE => "Catalog is not bound to this authenticated user",
            _ => "Media playback is not bound to this authenticated user",
        };
        assert_eq!(denial, json!({"detail":message}));
    }
    let spoof = format!("{A}&principal_scope=viewer:fixture-user-2");
    assert_eq!(
        get(worker, &spoof, Some(&reader), 200).await,
        json!({"progress":null,"provider_progress":null})
    );
    get(
        worker,
        &format!("{PATH}?work_id=missing"),
        Some(&reader),
        422,
    )
    .await;
    for (_, _, dir) in STORES {
        let epoch = worker
            .root
            .join(dir)
            .join(ozma_capability::leases::EPOCH_FILE);
        let prior = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        for path in [A, CONTINUE, BROWSE] {
            get(worker, path, Some(&reader), 503).await;
        }
        fs::write(epoch, prior).unwrap();
    }
}

pub(super) async fn reconcile(worker: &Generation, body: &Value, ids: &[&str]) {
    let reader = worker.auth.issue("fixture-user-1", &[Scope::Read]);
    let progress = &body["progress"];
    let path = if progress["edition_id"] == "jellyfin:fx-b" {
        B
    } else {
        A
    };
    assert_eq!(
        get(worker, path, Some(&reader), 200).await,
        json!({"progress":progress,"provider_progress":null})
    );
    let list = get(worker, CONTINUE, Some(&reader), 200).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item["provider_item_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    let provider_id = if path == A { "fx-a" } else { "fx-b" };
    if ids.contains(&provider_id) {
        let item = items
            .iter()
            .find(|item| item["provider_item_id"] == provider_id)
            .unwrap();
        assert_eq!(item["edition_id"], progress["edition_id"]);
        for key in ["work_id", "position_ms", "duration_ms", "updated_at"] {
            assert_eq!(item[key], progress[key]);
        }
    }
}

pub(super) async fn revoke(worker: &Generation, db: &rusqlite::Connection, body: &Value) {
    let change = |at: Option<&str>| {
        assert_eq!(db.execute("UPDATE media_offer_grants SET revoked_at=? WHERE principal_scope='viewer:fixture-user-1' AND grant_id='grant:fixture:fx-a'",[at]).unwrap(),1)
    };
    change(Some("2020-01-01T00:00:00+00:00"));
    reconcile(worker, body, &["fx-b", "fx-c"]).await;
    change(None);
    reconcile(worker, body, &["fx-a", "fx-b", "fx-c"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn progress_reads_require_existing_wal_and_pinned_index() {
    let (scratch, _) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let mut worker = Generation::start(&root, 1).await;
    let token = worker.auth.issue("fixture-user-1", &[Scope::Admin]);
    let dir = root.join("index");
    let file = dir.join("native.sqlite");
    let original = dir.join("original");
    // Close the last writable handle to checkpoint and remove both sidecars
    // after the lifecycle health probes have finished.
    ManuallyDrop::new(Scratch(dir.clone()))
        .open()
        .execute_batch("PRAGMA journal_mode=WAL; SELECT * FROM media_playback_progress")
        .unwrap();
    assert!(!dir.join("native.sqlite-wal").exists());
    let before = fs::read(&file).unwrap();
    for path in [A, CONTINUE, BROWSE] {
        get(&worker, path, Some(&token), 503).await;
        for suffix in ["wal", "shm"] {
            assert!(!dir.join(format!("native.sqlite-{suffix}")).exists());
        }
    }
    assert!(fs::read(&file).unwrap() == before);
    // Substitute a valid database with its own live sidecars. The worker's
    // launch-time inode must still prevent either projection from reading it.
    fs::rename(&file, &original).unwrap();
    fs::copy(&original, &file).unwrap();
    let hold_wal = || {
        let db = ManuallyDrop::new(Scratch(dir.clone())).open();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute_batch("SELECT count(*) FROM media_playback_progress")
            .unwrap();
        assert!(dir.join("native.sqlite-wal").is_file() && dir.join("native.sqlite-shm").is_file());
        db
    };
    let replacement = hold_wal();
    assert!(stores::valid(&root));
    for path in [A, CONTINUE, BROWSE] {
        get(&worker, path, Some(&token), 503).await;
    }
    drop(replacement);
    fs::rename(original, &file).unwrap();
    let _wal = hold_wal();
    for path in [A, CONTINUE, BROWSE] {
        get(&worker, path, Some(&token), 200).await;
    }
    worker.retire(false).await;
    for path in [A, CONTINUE, BROWSE] {
        get(&worker, path, Some(&token), 503).await;
    }
    assert!(!root.join("dispatches").exists());
}
